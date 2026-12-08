//! Agent organizations (milestone 8.3, ADRs 0035–0036): the driver around
//! the pure [`switchyard_tasks::organization::decide`].
//!
//! * **Organization** and **task graph** live in the pure state (agents,
//!   organization tasks) and in M6 tasks (one per organization task, created
//!   through the proposal path and decided by Core within the limits).
//! * **Runtime**: specialists work through ordinary M6 assignments (policies,
//!   approvals, read-only reviews, reports); supervisors run their own
//!   read-only sessions, a fresh one at each checkpoint (ADR 0059). One session at a time
//!   per organization workspace: Core alternates work and supervision.
//! * **Supervision**: every work turn ends in a checkpoint for the owner's
//!   supervisor, with Core-verified evidence (changed files from Git, files
//!   outside the scope). During a turn Core watches tool activity; work that
//!   starts to leave its scope is interrupted at once and its supervisor
//!   decides. Instructions reach a specialist in its next turn's context,
//!   never inside a running turn (steering is not verified for either CLI).
//!
//! Every decision is committed (state, events, subtasks, context, the next
//! assignment) before anything starts. Agents are never restarted
//! automatically after a Core restart.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use switchyard_agents::profiles::{self, Estimate, Override, Requirement};
use switchyard_agents::{AgentProvider, SessionAccess};
use switchyard_events::{DomainEvent, EventDraft, EventEnvelope, EventFilter, RecvError, new_id, now_ms};
use switchyard_protocol::methods::WorkflowsStartParams;
use switchyard_protocol::model::{
    OrgActivity, OrgAgentInfo, OrgContextEntry, OrgProfileInfo, OrgSettingsInfo, OrgTaskInfo, OrgUsage,
    OrganizationInfo, WorkflowInfo,
};
use switchyard_protocol::{ErrorCode, ProtocolError};
use switchyard_storage::organizations::{self as org_store, OrgRecord};
use switchyard_storage::tasks::{self as store, ProposalRecord, TaskRecord};
use switchyard_storage::workflows::{self as wf_store, WorkflowRecord};
use switchyard_storage::{Connection, StorageError};
use switchyard_tasks::organization::{
    self as org, Action, Activity, Agent, AgentKind, AgentStatus, Change, Checkpoint, CheckpointItem,
    ContextEntry, ContextKind, ContextStatus, Directive, Evidence, Input, Limits, Observation, OrgState,
    OrgStatus, OrgTask, Selected, TaskState, WorkKind, WorkerOutcome,
};
use switchyard_tasks::workflow::{Stage, WorkflowState, WorkflowStatus};
use switchyard_tasks::{AssignmentStatus, MessageKind, ProposalStatus, ReviewResult, Role, TaskStatus};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::assign::{NewAssignment, create_assignment};
use super::{
    Checked, TaskService, add_dependency_in_tx, check, insert_task_in_tx, invalid_params, invalid_state,
    new_message, record_message, refresh_readiness, set_status, task_context,
};
use crate::handlers::errors;
use crate::journal::{commit_checked, draft};
use crate::state::wait_shutdown;

// A supervisor's directive and a worker's report are parsed from journaled
// agent text: the journal must keep the whole block plus a preface, or every
// large plan is cut off and rejected (the stall of 2026-12-01).
const _: () = assert!(
    switchyard_tasks::organization::MAX_DIRECTIVE_BYTES + 8 * 1024
        <= switchyard_agents::event::MAX_DURABLE_MESSAGE
        && switchyard_tasks::MAX_REPORT_BYTES + 8 * 1024 <= switchyard_agents::event::MAX_DURABLE_MESSAGE
);

const WATCHED: [&str; 9] = [
    "agent.turn_completed",
    "agent.exited",
    "agent.failed",
    "agent.tool_started",
    "agent.tool_failed",
    "agent.permission_requested",
    "task.assignment_ended",
    "task.message_recorded",
    "task.status_changed",
];
/// Failed tool operations in one work turn that make Core interrupt it.
const MAX_TOOL_FAILURES: u32 = 3;
const ACTOR: &str = "organization";
/// Why Core closes a step it handed to the supervisor (a question, an unusable turn).
const HANDED_OFF: &str = "handed to its supervisor";

/// The project's organization settings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct OrgSettings {
    pub limits: Limits,
    pub estimates: Vec<Estimate>,
    pub overrides: Vec<Override>,
}

fn corrupt(e: serde_json::Error) -> StorageError {
    StorageError::Corrupt(format!("organization state: {e}"))
}

pub(super) fn state_of(r: &OrgRecord) -> Result<OrgState, StorageError> {
    serde_json::from_value(r.state.clone()).map_err(corrupt)
}

fn entries_of(c: &Connection, org: Uuid) -> Result<Vec<ContextEntry>, StorageError> {
    Ok(org_store::context(c, org)?
        .into_iter()
        .filter_map(|r| {
            Some(ContextEntry {
                seq: r.seq,
                kind: ContextKind::parse(&r.kind)?,
                status: ContextStatus::parse(&r.status)?,
                text: r.text,
                task: r.task_key,
                source: r.source,
                supersedes: r.supersedes,
            })
        })
        .collect())
}

pub(crate) fn settings_of(c: &Connection, project: Uuid) -> Result<(OrgSettings, i64), StorageError> {
    Ok(match org_store::settings(c, project)? {
        Some((v, rev)) => (serde_json::from_value(v).map_err(corrupt)?, rev),
        None => (OrgSettings::default(), 0),
    })
}

/// The content of the objective file for `task`'s organization, if `task` is
/// work in one and the objective has a description.
pub(crate) fn objective_for(c: &Connection, task: &TaskRecord) -> Result<Option<String>, StorageError> {
    let Some(rec) = org_store::for_task(c, task.id)? else { return Ok(None) };
    Ok(org::objective_file(&state_of(&rec)?))
}

/// Writes the objective file into an organization's workspace (in
/// `org::BRIEFING_DIR`, which ignores itself in Git). Returns whether it is
/// there to point to. Never writes through a symlink and never touches a
/// `.switchyard` folder of the project's own (one without Switchyard's
/// `.gitignore`); a failure only means the prompts do not mention the file.
pub(crate) async fn write_objective(workspace: &str, content: String) -> bool {
    write_briefing(workspace, vec![("objective.md".into(), content)]).await
}

/// Writes files (by name) into the workspace's briefing folder, with the same
/// guarantees as [`write_objective`]: the members' report files (ADR 0052).
pub(crate) async fn write_briefing(workspace: &str, files: Vec<(String, String)>) -> bool {
    let workspace = std::path::PathBuf::from(workspace);
    let result = tokio::task::spawn_blocking(move || write_briefing_sync(&workspace, &files)).await;
    match result {
        Ok(Ok(written)) => written,
        Ok(Err(err)) => {
            tracing::warn!(?err, "cannot write the briefing files");
            false
        }
        Err(err) => {
            tracing::warn!(?err, "cannot write the briefing files");
            false
        }
    }
}

#[cfg(test)]
fn write_objective_sync(workspace: &std::path::Path, content: &str) -> std::io::Result<bool> {
    write_briefing_sync(workspace, &[("objective.md".into(), content.into())])
}

fn write_briefing_sync(workspace: &std::path::Path, files: &[(String, String)]) -> std::io::Result<bool> {
    use std::io::Write;
    let dir = workspace.join(org::BRIEFING_DIR);
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if !m.is_dir() => return Ok(false),
        Ok(_) => {
            let ours = std::fs::symlink_metadata(dir.join(".gitignore")).is_ok_and(|m| m.is_file())
                && std::fs::read_to_string(dir.join(".gitignore"))
                    .is_ok_and(|s| s == org::BRIEFING_GITIGNORE);
            if !ours {
                return Ok(false);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir(&dir)?,
        Err(e) => return Err(e),
    }
    // A fresh file renamed into place replaces whatever is at the name (a
    // symlink included) instead of writing through it.
    let put = |name: &str, text: &str| -> std::io::Result<()> {
        let tmp = dir.join(format!(".{name}.{}.tmp", new_id()));
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(text.as_bytes())?;
        drop(f);
        std::fs::rename(&tmp, dir.join(name)).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    };
    put(".gitignore", org::BRIEFING_GITIGNORE)?;
    for (name, text) in files {
        // Names are Core's own (`objective.md`, `report-<task key>.md`); never a path.
        if name.contains('/') || name.starts_with('.') {
            continue;
        }
        put(name, text)?;
    }
    Ok(true)
}

/// What earlier teams of `project` decided and found ([`org::KNOWLEDGE_FILE`],
/// ADR 0063), redacted, and how many entries it holds; `None` when nothing.
pub(crate) fn knowledge_for(c: &Connection, project: Uuid) -> Result<Option<(String, usize)>, StorageError> {
    let mut teams = Vec::new();
    for rec in org_store::ended_in_project(c, project, org::KNOWLEDGE_TEAMS)? {
        let title = switchyard_storage::tasks::get_task(c, rec.task_id).map(|t| t.title).unwrap_or_default();
        teams.push(org::EarlierTeam {
            title,
            status: rec.status.clone(),
            entries: entries_of(c, rec.task_id)?,
        });
    }
    Ok(org::knowledge_file(&teams)
        .map(|(text, n)| (switchyard_events::redact::redact_str(&text).into_owned(), n)))
}

/// The file name of a briefing file path (`.switchyard/<name>`).
pub(crate) fn briefing_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

/// The file name of [`org::CONTEXT_FILE`] inside the briefing folder.
pub(crate) fn context_file_name() -> String {
    org::CONTEXT_FILE.rsplit('/').next().unwrap_or("context.md").to_owned()
}

/// The shared context file of `task`'s organization and the brief's index
/// lines for it (ADR 0063), if `task` is a specialist's work in one.
pub(crate) fn context_for(
    c: &Connection,
    task: &TaskRecord,
) -> Result<Option<(String, Vec<String>)>, StorageError> {
    let Some(rec) = org_store::for_task(c, task.id)? else { return Ok(None) };
    if rec.task_id == task.id {
        return Ok(None);
    }
    let state = state_of(&rec)?;
    let Some(t) = state.task_by_id(task.id) else { return Ok(None) };
    let entries = entries_of(c, rec.task_id)?;
    Ok(Some((org::context_file(&entries), org::worker_context_index(&state, &t.key, &entries))))
}

/// The organization brief of a specialist's task context, if `task` is work
/// in an organization.
pub(crate) fn brief_for(c: &Connection, task: &TaskRecord) -> Result<Option<org::OrgBrief>, StorageError> {
    let Some(rec) = org_store::for_task(c, task.id)? else { return Ok(None) };
    if rec.task_id == task.id {
        return Ok(None);
    }
    let state = state_of(&rec)?;
    let Some(t) = state.task_by_id(task.id) else { return Ok(None) };
    let entries = entries_of(c, rec.task_id)?;
    Ok(org::worker_brief(&state, &t.key, &entries, &t.current_instructions))
}

/// The command ledger's calls (ADR 0051) as recovery records: a call's state only
/// from its recorded end; output redacted again, because it reaches a prompt.
pub(super) fn recovery_calls(
    records: Vec<switchyard_protocol::methods::CommandRecord>,
    workspace: &str,
) -> Vec<org::recovery::Call> {
    use org::recovery::{Call, CallState, file_ops};
    use switchyard_events::redact::redact_string;
    records
        .into_iter()
        .map(|c| {
            let state = CallState::of(&c.status, c.exit_code);
            let stderr = c.stderr.as_deref().filter(|e| !e.trim().is_empty());
            let output = match (state, stderr) {
                (CallState::Failed, Some(e)) => Some(e.to_owned()),
                _ => c.output.clone(),
            }
            .map(redact_string);
            let files = if c.command.is_none() { file_ops(&c.tool, &c.input, workspace) } else { Vec::new() };
            Call {
                tool: c.tool,
                command: c.command,
                state,
                exit_code: c.exit_code,
                duration_ms: c.duration_ms,
                output,
                output_partial: c.output_truncated,
                files,
            }
        })
        .collect()
}

fn item_label(i: &CheckpointItem) -> String {
    match i {
        CheckpointItem::Plan => "plan".into(),
        CheckpointItem::Reported { task, .. } => format!("review {task}"),
        CheckpointItem::Observed { task, .. } => format!("observation on {task}"),
        CheckpointItem::Escalated { from, .. } => format!("escalation from {from}"),
        CheckpointItem::Answer { .. } => "your answer".into(),
        CheckpointItem::Rejected { .. } => "rejected directive".into(),
        CheckpointItem::Unfinished { .. } => "unfinished turn".into(),
        CheckpointItem::Instruction { from, .. } => format!("instruction from {from}"),
        CheckpointItem::ChildrenFinished => "scope finished".into(),
    }
}

/// What Core does after committing a decision.
struct Followup {
    action: Action,
    assignment: Option<Uuid>,
    /// The supervisor session to stop before anything else starts.
    stop_session: Option<Uuid>,
    /// The team is paused after the decision (ADR 0058: the gate follows it).
    paused: Option<bool>,
}

/// In-memory counters of failed tool operations per running assignment.
#[derive(Clone, Default)]
pub(crate) struct Monitor {
    failures: Arc<Mutex<HashMap<Uuid, u32>>>,
}

impl Monitor {
    fn count(&self, assignment: Uuid) -> u32 {
        let mut m = self.failures.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let n = m.entry(assignment).or_insert(0);
        *n += 1;
        *n
    }
}

/// Paths a tool request would change, relative to the workspace when inside it.
fn changed_paths(tool: &str, input: &Value, workspace: &str) -> Vec<String> {
    let rel = |p: &str| -> String {
        let base = workspace.trim_end_matches('/');
        p.strip_prefix(&format!("{base}/")).map(str::to_owned).unwrap_or_else(|| p.to_owned())
    };
    let mut out = Vec::new();
    match tool {
        "Write" | "Edit" => {
            if let Some(p) = input.get("file_path").and_then(Value::as_str) {
                out.push(rel(p));
            }
        }
        "NotebookEdit" => {
            if let Some(p) = input.get("notebook_path").and_then(Value::as_str) {
                out.push(rel(p));
            }
        }
        "apply_patch" => {
            for c in input.get("changes").and_then(Value::as_array).into_iter().flatten() {
                if let Some(p) = c.get("path").and_then(Value::as_str) {
                    out.push(rel(p));
                }
            }
        }
        _ => {}
    }
    out
}

impl TaskService {
    // --- settings ------------------------------------------------------------------

    async fn catalogs(&self) -> Vec<switchyard_agents::ModelCatalog> {
        let mut out = Vec::new();
        for p in AgentProvider::ALL {
            let a = self.agents.availability(*p, false).await;
            if a.installed && a.error.is_none() {
                out.push(self.agents.models(*p, false).await);
            }
        }
        out
    }

    pub async fn org_settings(&self, project_id: Uuid) -> Result<OrgSettingsInfo, ProtocolError> {
        let (s, revision) =
            self.storage.call(move |c| settings_of(c, project_id)).await.map_err(errors::storage)?;
        let catalogs = self.catalogs().await;
        let profiles = profiles::profiles(&catalogs, &s.estimates)
            .into_iter()
            .map(|p| OrgProfileInfo {
                provider: p.provider.as_str().into(),
                model: p.model.clone(),
                display: p.display.clone(),
                summary: p.describe(),
                runtime: serde_json::to_value(&p.runtime).unwrap_or(Value::Null),
                skills: serde_json::to_value(&p.skills).unwrap_or(Value::Null),
            })
            .collect();
        Ok(OrgSettingsInfo {
            project_id,
            limits: serde_json::to_value(&s.limits).unwrap_or(Value::Null),
            estimates: serde_json::to_value(&s.estimates).unwrap_or(Value::Null),
            overrides: serde_json::to_value(&s.overrides).unwrap_or(Value::Null),
            revision,
            profiles,
            skills: profiles::SKILLS.iter().map(|s| (*s).to_owned()).collect(),
        })
    }

    pub async fn set_org_settings(
        &self,
        project_id: Uuid,
        limits: Option<Value>,
        estimates: Option<Value>,
        overrides: Option<Value>,
    ) -> Result<OrgSettingsInfo, ProtocolError> {
        let bad = |what: &str, e: serde_json::Error| invalid_params(format!("{what}: {e}"));
        let limits: Option<Limits> =
            limits.map(serde_json::from_value).transpose().map_err(|e| bad("limits", e))?;
        if let Some(l) = &limits {
            l.validate().map_err(invalid_params)?;
        }
        let estimates: Option<Vec<Estimate>> =
            estimates.map(serde_json::from_value).transpose().map_err(|e| bad("estimates", e))?;
        for e in estimates.iter().flatten() {
            if AgentProvider::ALL.iter().all(|p| p.as_str() != e.provider) {
                return Err(invalid_params(format!("unknown provider {}", e.provider)));
            }
            if let Some(k) = e.skills.keys().find(|k| !profiles::SKILLS.contains(&k.as_str())) {
                return Err(invalid_params(format!("unknown skill {k}")));
            }
            if e.relative_cost.is_some_and(|c| !(1..=5).contains(&c))
                || e.relative_speed.is_some_and(|c| !(1..=5).contains(&c))
            {
                return Err(invalid_params("relative cost and speed are 1 to 5"));
            }
        }
        let overrides: Option<Vec<Override>> =
            overrides.map(serde_json::from_value).transpose().map_err(|e| bad("overrides", e))?;
        for o in overrides.iter().flatten() {
            if !profiles::SKILLS.contains(&o.skill.as_str()) {
                return Err(invalid_params(format!("unknown skill {}", o.skill)));
            }
            let Some(p) = AgentProvider::ALL.iter().find(|p| p.as_str() == o.provider) else {
                return Err(invalid_params(format!("unknown provider {}", o.provider)));
            };
            self.agents.models(*p, false).await.validate(o.model.as_deref()).map_err(invalid_params)?;
        }
        let new_limits = limits.clone();
        commit_checked(&self.storage, &self.bus, move |tx| {
            let (mut s, _) = settings_of(tx, project_id)?;
            let before = org_store::settings(tx, project_id)?.map(|(v, _)| v);
            if let Some(l) = limits {
                s.limits = l;
            }
            if let Some(e) = estimates {
                s.estimates = e;
            }
            if let Some(o) = overrides {
                s.overrides = o;
            }
            let after = serde_json::to_value(&s).map_err(corrupt)?;
            let revision = org_store::put_settings(tx, project_id, &after, now_ms())?;
            let ctx = switchyard_events::EventContext { project_id: Some(project_id), ..Default::default() };
            let drafts = vec![draft(
                DomainEvent::OrganizationSettingsChanged { project_id, before, after, revision },
                &ctx,
            )?];
            Ok(Ok(((), drafts)))
        })
        .await?;
        // Running organizations of the project get the new limits.
        if let Some(l) = new_limits {
            let active = self.storage.call(|c| org_store::active(c)).await.map_err(errors::storage)?;
            for o in active.into_iter().filter(|o| o.project_id == project_id) {
                self.apply_org(o.task_id, Input::SetLimits(l.clone()), None).await?;
            }
        }
        self.org_settings(project_id).await
    }

    // --- start ---------------------------------------------------------------------

    /// Starts an organization for a ready task (`workflows.start` with
    /// `definition: organization`).
    pub(super) async fn start_organization(
        &self,
        task: TaskRecord,
        p: WorkflowsStartParams,
        actor: String,
    ) -> Result<WorkflowInfo, ProtocolError> {
        let project_id = task.project_id;
        let (settings, _) =
            self.storage.call(move |c| settings_of(c, project_id)).await.map_err(errors::storage)?;
        let catalogs = self.catalogs().await;
        let lead = match &p.lead {
            Some(b) => {
                let provider: AgentProvider = b
                    .provider
                    .parse()
                    .map_err(|_| invalid_params(format!("unknown provider {}", b.provider)))?;
                self.check_provider(provider, Role::Review).await?;
                if !switchyard_agents::capabilities(provider).resume_session.is_supported() {
                    return Err(invalid_params(
                        "the lead supervisor's provider must be able to resume sessions",
                    ));
                }
                self.agents
                    .models(provider, false)
                    .await
                    .validate(b.model.as_deref())
                    .map_err(invalid_params)?;
                Selected {
                    provider: b.provider.clone(),
                    model: b.model.clone(),
                    rationale: "chosen by you when starting".into(),
                }
            }
            None => {
                let req =
                    Requirement { skills: vec!["reasoning".into()], supervisor: true, ..Default::default() };
                let c = profiles::select(
                    &profiles::profiles(&catalogs, &settings.estimates),
                    &req,
                    &settings.overrides,
                )
                .map_err(|e| ProtocolError::new(ErrorCode::AgentUnavailable, e))?;
                Selected { provider: c.provider.as_str().into(), model: c.model, rationale: c.rationale }
            }
        };
        let workspace = match p.workspace_id {
            Some(id) => {
                let w = self.workspaces.record(id).await?;
                if w.project_id != project_id {
                    return Err(invalid_params("the workspace belongs to another project"));
                }
                w
            }
            None => {
                let name = format!("task-{}", &task.id.simple().to_string()[..12]);
                let id = self.workspaces.create(project_id, Some(name), None).await?.id;
                self.workspaces.record(id).await?
            }
        };
        let workspace_id = workspace.id;
        let base_commit = workspace.base_commit.clone();
        // ADR 0057: no team starts without a budget.
        let limits = settings.limits.clone().with_default_budget();
        let task_id = task.id;
        let lock = self.workflow_lock(task_id);
        let _guard = lock.lock().await;
        let started_by = actor.clone();
        let followup = commit_checked(&self.storage, &self.bus, move |tx| {
            let now = now_ms();
            let mut drafts = Vec::new();
            let t = store::get_task(tx, task_id)?;
            if t.status != TaskStatus::Ready || store::open_assignment(tx, task_id)?.is_some() {
                return Ok(Err(invalid_state("the task changed meanwhile; it is no longer ready")));
            }
            let lead_agent = Agent {
                id: new_id(),
                key: org::LEAD.into(),
                title: "Lead supervisor".into(),
                kind: AgentKind::Supervisor,
                reports_to: None,
                responsibility: format!("Deliver the objective: {}", t.title),
                scope: Vec::new(),
                capabilities: vec!["reasoning".into()],
                provider: lead.provider.clone(),
                model: lead.model.clone(),
                selection: lead.rationale.clone(),
                status: AgentStatus::Idle,
                created_by: started_by.clone(),
                depth: 1,
            };
            let objective = OrgTask {
                key: org::ROOT.into(),
                task_id: Some(task_id),
                title: t.title.clone(),
                description: t.description.clone(),
                work: WorkKind::Coordination,
                parent: None,
                owner: org::LEAD.into(),
                scope: Vec::new(),
                acceptance: t.acceptance_criteria.clone(),
                depends_on: Vec::new(),
                state: TaskState::Planning,
                corrections: 0,
                attempts: 0,
                turns: 0,
                retries: 0,
                late: false,
                instructions: Vec::new(),
                current_instructions: Vec::new(),
                refs: Vec::new(),
                auto_accept: false,
                sent_back: false,
                summary: None,
                created_by: started_by.clone(),
                last_turn: None,
            };
            let empty = OrgState {
                status: OrgStatus::Running,
                reason: None,
                limits: limits.clone(),
                agents: Vec::new(),
                tasks: Vec::new(),
                queue: Vec::new(),
                activity: Activity::Idle,
                repairs: 0,
                supervision_turns: 0,
                started_at_ms: now,
                cost_usd: 0.0,
                tokens: 0,
                usage: Default::default(),
                supervisor_sessions: Default::default(),
                budget_revision: 0,
                budget_warned: None,
                question_from: None,
                open_question: None,
                final_summary: None,
                sessions: BTreeMap::new(),
                turn_after_seq: 0,
                supervising_session: None,
                dead_ends_reported: Vec::new(),
                scope_agreed: false,
                turns_since_progress: 0,
                supervision_turns_granted: 0,
                goal: None,
                goal_due: false,
                last_goal_check_ms: 0,
                supervision_failures: 0,
                unavailable: Default::default(),
                resume_at_ms: None,
                auto_resumes: 0,
                interventions: Vec::new(),
                intervention_seq: 0,
            };
            let workflow = WorkflowRecord {
                task_id,
                project_id: t.project_id,
                definition: org::DEFINITION.into(),
                version: org::VERSION,
                config: json!({ "bindings": super::workflow::default_bindings(), "lead": lead, "limits": limits }),
                workspace_id: Some(workspace_id),
                status: WorkflowStatus::Running.as_str().into(),
                stage: None,
                step_key: None,
                reason: Some("the organization is working on the objective".into()),
                state: serde_json::to_value(WorkflowState { status: WorkflowStatus::Running, ..Default::default() })
                    .map_err(corrupt)?,
                last_event_seq: switchyard_storage::events::last_seq(tx)?.unwrap_or(0),
                revision: 1,
                started_by: started_by.clone(),
                created_at_ms: now,
                updated_at_ms: now,
                ended_at_ms: None,
                integration_id: None,
            };
            match wf_store::insert_workflow(tx, &workflow) {
                Ok(()) => {}
                Err(StorageError::Conflict(m)) => return Ok(Err(ProtocolError::new(ErrorCode::Conflict, m))),
                Err(e) => return Err(e),
            }
            let record = OrgRecord {
                task_id,
                project_id: t.project_id,
                workspace_id,
                status: "running".into(),
                reason: None,
                state: serde_json::to_value(&empty).map_err(corrupt)?,
                base_commit: base_commit.clone(),
                last_event_seq: workflow.last_event_seq,
                revision: 1,
                started_by: started_by.clone(),
                created_at_ms: now,
                updated_at_ms: now,
                ended_at_ms: None,
            };
            org_store::insert(tx, &record)?;
            let ctx = task_context(&t);
            drafts.push(draft(
                DomainEvent::WorkflowStarted {
                    definition: org::DEFINITION.into(),
                    version: org::VERSION,
                    workspace_id: Some(workspace_id),
                    bindings: workflow.config["bindings"].clone(),
                    started_by: started_by.clone(),
                },
                &ctx,
            )?);
            drafts.push(draft(
                DomainEvent::OrganizationStarted {
                    lead: serde_json::to_value(&lead_agent).map_err(corrupt)?,
                    limits: serde_json::to_value(&limits).map_err(corrupt)?,
                    workspace_id,
                    started_by: started_by.clone(),
                },
                &ctx,
            )?);
            check!(set_status(
                tx,
                task_id,
                TaskStatus::InProgress,
                Some("the agent organization is working on it".into()),
                None,
                None,
                now,
                &mut drafts
            )?);
            let input = Input::Start { objective: Box::new(objective), lead: Box::new(lead_agent), now_ms: now };
            let f = check!(decide_in_tx(tx, task_id, &input, None, now, &mut drafts)?);
            Ok(Ok((f, drafts)))
        })
        .await?;
        drop(_guard);
        if let Some(f) = followup {
            self.perform_org(task_id, f);
        }
        self.workflow_required(task_id).await
    }

    // --- decisions -----------------------------------------------------------------

    /// Decides on `input` and commits it (with `seq` marked processed), then
    /// performs the follow-up. Serialized per organization.
    pub(super) async fn apply_org(
        &self,
        task_id: Uuid,
        input: Input,
        seq: Option<i64>,
    ) -> Result<(), ProtocolError> {
        let lock = self.workflow_lock(task_id);
        let guard = lock.lock().await;
        let f = commit_checked(&self.storage, &self.bus, move |tx| {
            let mut drafts = Vec::new();
            if org_store::find(tx, task_id)?.is_none() {
                return Ok(Ok((None, drafts)));
            }
            if let Some(seq) = seq
                && !org_store::advance_seq(tx, task_id, seq)?
            {
                return Ok(Ok((None, drafts)));
            }
            let f = check!(decide_in_tx(tx, task_id, &input, seq, now_ms(), &mut drafts)?);
            Ok(Ok((f, drafts)))
        })
        .await?;
        drop(guard);
        if let Some(f) = f {
            self.perform_org(task_id, f);
        }
        Ok(())
    }

    fn perform_org(&self, task_id: Uuid, f: Followup) {
        // Any decision that leaves the team running opens its gate (Resume,
        // Reopen, Start); a paused one keeps it closed (ADR 0058). The sessions
        // closing takes stay in the gate's halting set: `pause_team` halts and
        // stops every one of them.
        match f.paused {
            Some(false) => self.gate.open(task_id),
            Some(true) if !self.gate.is_closed(task_id) => {
                let _ = self.gate.close(task_id);
            }
            _ => {}
        }
        let svc = self.clone();
        tokio::spawn(async move {
            if let Some(s) = f.stop_session {
                svc.stop_session(s).await;
            }
            match f.action {
                Action::None => {}
                Action::Supervise { checkpoint } => {
                    if let Err(e) = svc.run_supervision(task_id, checkpoint).await {
                        tracing::warn!(%task_id, ?e, "a supervision turn could not start");
                        let _ = svc
                            .apply_org(
                                task_id,
                                Input::Interrupted {
                                    reason: format!("the supervision turn could not start: {}", e.message),
                                },
                                None,
                            )
                            .await;
                    }
                }
                Action::Work { task, .. } => {
                    if let Some(id) = f.assignment
                        && let Err(e) = svc.start_assignment(id).await
                    {
                        // `start_assignment` ended the assignment as failed; that event
                        // reaches the organization as a failed turn.
                        tracing::warn!(%task_id, %task, ?e, "a work turn could not start");
                    }
                }
                Action::Interrupt { task, intervention } => {
                    let reason = if intervention.is_some() {
                        "interrupted by an intervention (ADR 0055) so its supervisor can decide"
                    } else {
                        "Switchyard interrupted the turn so its supervisor can decide"
                    };
                    if let Err(error) = svc.interrupt_work(task_id, &task, reason).await
                        && let Some(id) = intervention
                    {
                        let _ = svc.apply_org(task_id, Input::InterventionFailed { id, error }, None).await;
                    }
                }
                Action::Stop => {
                    let rec = svc.storage.call(move |c| org_store::get(c, task_id)).await;
                    if let Ok(rec) = rec
                        && let Ok(state) = state_of(&rec)
                    {
                        for t in state.tasks.iter().filter_map(|t| t.task_id) {
                            if let Ok(Some(a)) = svc.storage.call(move |c| store::open_assignment(c, t)).await
                            {
                                let _ = svc
                                    .cancel_assignment(
                                        a.id,
                                        Some("the organization was cancelled".into()),
                                        ACTOR.into(),
                                    )
                                    .await;
                            }
                        }
                        for s in state.sessions.values() {
                            svc.stop_session(*s).await;
                        }
                    }
                }
                Action::Deliver { .. } => {
                    // The workflow is in its delivery stage now: M8.2 takes over.
                    svc.perform(
                        task_id,
                        super::workflow::Followup {
                            action: switchyard_tasks::workflow::Action::Prepare,
                            assignment: None,
                            repair_error: None,
                            by: None,
                        },
                    );
                }
            }
        });
    }

    /// Ends the open assignment of `key`'s turn; `Err` says why it could not.
    async fn interrupt_work(&self, org_task: Uuid, key: &str, reason: &str) -> Result<(), String> {
        let key = key.to_owned();
        let found = self
            .storage
            .call(move |c| {
                let rec = org_store::get(c, org_task)?;
                let state = state_of(&rec)?;
                Ok(match state.task(&key).and_then(|t| t.task_id) {
                    Some(t) => store::open_assignment(c, t)?,
                    None => None,
                })
            })
            .await;
        match found {
            // No open assignment: the turn has ended; its end settles the organization.
            Ok(None) => Ok(()),
            Ok(Some(a)) => match self.cancel_assignment(a.id, Some(reason.into()), ACTOR.into()).await {
                Ok(_) => Ok(()),
                Err(e) => {
                    tracing::warn!(%org_task, ?e, "cannot interrupt a work turn");
                    Err(e.message)
                }
            },
            Err(e) => Err(e.to_string()),
        }
    }

    // --- supervision ---------------------------------------------------------------

    async fn run_supervision(&self, task_id: Uuid, checkpoint: Checkpoint) -> Result<(), ProtocolError> {
        let (rec, state, entries, usage) = self
            .storage
            .call(move |c| {
                let rec = org_store::get(c, task_id)?;
                let mut state = state_of(&rec)?;
                let entries = entries_of(c, task_id)?;
                // ADR 0057: the budget section shows what the journal has now.
                let usage = super::usage::breakdown(c, task_id)?;
                state.set_usage(usage.total.clone());
                Ok((rec, state, entries, usage))
            })
            .await
            .map_err(errors::storage)?;
        let Activity::Supervising { checkpoint: current } = &state.activity else { return Ok(()) };
        if *current != checkpoint {
            return Ok(());
        }
        let agent = state
            .agent(&checkpoint.supervisor)
            .cloned()
            .ok_or_else(|| invalid_state("the supervisor is not in the organization"))?;
        self.wait_for_reported_stops(rec.workspace_id).await;
        self.wait_for_free_workspace(rec.workspace_id).await;
        let project = rec.project_id;
        let (settings, _) =
            self.storage.call(move |c| settings_of(c, project)).await.map_err(errors::storage)?;
        let available: Vec<String> = profiles::profiles(&self.catalogs().await, &settings.estimates)
            .iter()
            .map(profiles::Profile::describe)
            .collect();
        let w = self.workspaces.record(rec.workspace_id).await?;
        let objective = match org::objective_file(&state) {
            Some(content) => write_objective(&w.path, content).await,
            None => false,
        };
        let instructions = super::assign::project_instructions(&w.path);
        let mut reports = self.reports(&rec, &state, &checkpoint.task).await;
        if !reports.digests.is_empty() {
            let files = reports
                .digests
                .iter()
                .map(|(k, d)| {
                    let text =
                        switchyard_events::redact::redact_str(&org::digest::render_full(d)).into_owned();
                    (org::digest::report_file_name(k), text)
                })
                .collect();
            reports.files = write_briefing(&w.path, files).await;
        }
        // ADR 0063: the shared context in full, so the prompt can index long entries.
        let context = switchyard_events::redact::redact_str(&org::context_file(&entries)).into_owned();
        reports.context_file = write_briefing(&w.path, vec![(context_file_name(), context)]).await;
        let project_id = rec.project_id;
        if let Ok(Some((text, n))) = self.storage.call(move |c| knowledge_for(c, project_id)).await
            && write_briefing(&w.path, vec![(briefing_name(org::KNOWLEDGE_FILE), text)]).await
        {
            reports.knowledge = n;
        }
        let project_id = rec.project_id;
        reports.review_required = self
            .storage
            .call(move |c| switchyard_storage::integrations::settings(c, project_id))
            .await
            .is_ok_and(|s| s.require_review);
        reports.team = self.team_status_section(&rec, &checkpoint.task).await;
        reports.usage = Some(usage);
        reports.recovery = self.recovery(task_id, &checkpoint, &w.path).await;
        let prompt = org::render_supervisor(
            &state,
            &checkpoint,
            &entries,
            &available,
            objective.then_some(org::OBJECTIVE_FILE),
            &instructions,
            &reports,
        );
        let provider: AgentProvider = agent
            .provider
            .parse()
            .map_err(|_| invalid_state(format!("unknown provider {}", agent.provider)))?;
        // ADR 0059: every supervision turn is a fresh session. The prompt is
        // the whole current state, rebuilt by Core; resuming would resend
        // every earlier, superseded prompt and tool output with each request.
        let session = self
            .agents
            .start(
                provider,
                SessionAccess::Review,
                rec.workspace_id,
                Some(project),
                None,
                agent.model.clone(),
            )
            .await?;
        let session_id = session.id;
        let key = agent.key.clone();
        let recorded = commit_checked(&self.storage, &self.bus, move |tx| {
            let rec = org_store::get(tx, task_id)?;
            let mut state = state_of(&rec)?;
            if !matches!(&state.activity, Activity::Supervising { checkpoint: c } if c.supervisor == key) {
                return Ok(Err(invalid_state("the organization moved on")));
            }
            if state.status != OrgStatus::Running {
                return Ok(Err(invalid_state(format!("the team is {}", state.status.as_str()))));
            }
            state.sessions.insert(key.clone(), session_id);
            state.supervisor_sessions.insert(session_id, key.clone());
            state.turn_after_seq = switchyard_storage::events::last_seq(tx)?.unwrap_or(0);
            state.supervising_session = Some(session_id);
            let value = serde_json::to_value(&state).map_err(corrupt)?;
            org_store::update(
                tx,
                task_id,
                rec.revision,
                &rec.status,
                rec.reason.as_deref(),
                &value,
                false,
                now_ms(),
            )?;
            Ok(Ok(((), Vec::new())))
        })
        .await;
        if let Err(e) = recorded {
            self.stop_session(session_id).await;
            return Err(e);
        }
        // ADR 0058: registered before the prompt goes out, or refused if paused.
        if !self.gate.register(task_id, session_id) {
            self.stop_session(session_id).await;
            return Err(invalid_state("the team was paused"));
        }
        if let Err(e) = self.agents.send(session_id, prompt, false).await {
            self.stop_session(session_id).await;
            return Err(e);
        }
        Ok(())
    }

    /// The assistant text of a supervision turn, and whether the journal cut
    /// any of it to its bound (`MAX_DURABLE_MESSAGE`).
    pub(super) async fn supervision_text(
        &self,
        session_id: Uuid,
        after: i64,
        until: i64,
        result: Option<String>,
    ) -> Result<(String, bool), ProtocolError> {
        let mut text = String::new();
        let mut cut = false;
        let mut after = after;
        loop {
            let page = self
                .bus
                .read(EventFilter {
                    after_seq: Some(after),
                    session_id: Some(session_id),
                    event_types: vec!["agent.message".into()],
                    limit: 500,
                    ..Default::default()
                })
                .await
                .map_err(|e| errors::internal("journal read failed", e))?;
            let full = page.len() == 500;
            for e in page.iter().filter(|e| e.seq < until) {
                if let Ok(DomainEvent::AgentMessage { text: t, truncated, .. }) = e.decode() {
                    cut |= truncated;
                    text.push_str(&t);
                    text.push_str("\n\n");
                }
            }
            match page.last() {
                Some(last) if full && last.seq < until => after = last.seq,
                _ => break,
            }
        }
        if let Some(r) = result {
            // The result carries no flag; at the bound it was cut.
            cut |= r.len() + 4 > switchyard_agents::event::MAX_DURABLE_MESSAGE;
            text.push_str(&r);
        }
        Ok((text, cut))
    }

    /// Turns a supervisor's text into a decision input: the parsed directive,
    /// Core's provider/model choice for every requested agent, ids for new
    /// agents and tasks, and the review gate before delivery.
    async fn supervised_input(
        &self,
        rec: &OrgRecord,
        state: &OrgState,
        agent: &str,
        text: &str,
        cut_off: bool,
    ) -> Input {
        let now = now_ms();
        let mut directive = org::parse_reply(text, cut_off).map_err(|e| e.to_string());
        let mut selections = BTreeMap::new();
        let mut new_ids = BTreeMap::new();
        if let Ok(d) = &directive {
            let project = rec.project_id;
            let settings =
                self.storage.call(move |c| settings_of(c, project)).await.map(|s| s.0).unwrap_or_default();
            let mut profiles = profiles::profiles(&self.catalogs().await, &settings.estimates);
            // A provider that is out is never chosen for new work.
            let now = now_ms();
            profiles.retain(|p| state.outage(p.provider.as_str(), now).is_none());
            let coder = state
                .agents
                .iter()
                .chain(std::iter::empty())
                .find(|a| a.kind == AgentKind::Specialist && a.capabilities.iter().any(|c| c == "coding"))
                .and_then(|a| a.provider.parse::<AgentProvider>().ok());
            for a in &d.agents {
                let reviewer = a.capabilities.iter().any(|c| c == "review");
                let req = Requirement {
                    skills: a.capabilities.clone(),
                    supervisor: a.kind == AgentKind::Supervisor,
                    requested_provider: a.provider.clone(),
                    requested_model: a.model.clone(),
                    independent_of: if reviewer { coder } else { None },
                };
                let choice = profiles::select(&profiles, &req, &settings.overrides).map(|c| Selected {
                    provider: c.provider.as_str().into(),
                    model: c.model,
                    rationale: c.rationale,
                });
                selections.insert(a.key.clone(), choice);
                new_ids.insert(format!("agent:{}", a.key), new_id());
            }
            for t in &d.tasks {
                new_ids.insert(format!("task:{}", t.key), new_id());
            }
            if d.done
                && let Activity::Supervising { checkpoint } = &state.activity
                && checkpoint.task == org::ROOT
                && let Err(why) = self.review_gate(rec).await
            {
                directive = Err(why);
            }
        }
        if let Ok(d) = &mut directive {
            // Keep the directive's own shape; nothing else to normalize.
            let _: &mut Directive = d;
        }
        // The block as sent, for a rejection's retry (ADR 0059: the next session is
        // fresh). Agent text, so redacted like the journal.
        let block = directive
            .is_err()
            .then(|| {
                org::directive_block(text).map(|b| switchyard_events::redact::redact_str(b).into_owned())
            })
            .flatten();
        Input::Supervised { agent: agent.into(), directive, block, selections, new_ids, now_ms: now }
    }

    /// Before the objective goes to delivery: if the project requires a review
    /// (M7 settings), an approved review in the organization must have seen
    /// exactly the current content (ADR 0029).
    async fn review_gate(&self, rec: &OrgRecord) -> Result<(), String> {
        let (project, root, ws) = (rec.project_id, rec.task_id, rec.workspace_id);
        let (required, review) = self
            .storage
            .call(move |c| {
                let required = switchyard_storage::integrations::settings(c, project)?.require_review;
                let review = super::latest_review_in_tree(c, root)?;
                Ok((required, review))
            })
            .await
            .map_err(|e| e.to_string())?;
        if !required {
            return Ok(());
        }
        let ask = "this project requires an independent review of the final content before delivery: add a review \
                   task, owned by a specialist, that depends on all other work";
        let Some((outcome, tree, review_ws)) = review else { return Err(ask.into()) };
        if outcome.as_deref() != Some("review: approved") || review_ws != ws {
            return Err(format!("{ask} (the latest review did not approve)"));
        }
        let w = self.workspaces.record(ws).await.map_err(|e| e.message)?;
        let current = self.workspaces.content_tree(&w).await.map_err(|e| e.to_string())?;
        if tree.as_deref() != Some(current.as_str()) {
            return Err(format!("{ask} (the workspace changed after the latest approved review)"));
        }
        Ok(())
    }

    async fn evidence(&self, rec: &OrgRecord, state: &OrgState, task: &str) -> Evidence {
        let Some(base) = rec.base_commit.clone() else { return Evidence::default() };
        let Ok(w) = self.workspaces.record(rec.workspace_id).await else { return Evidence::default() };
        let changed = match self.workspaces.changed_files(&w, &base).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(?e, "cannot read the workspace's changed files");
                return Evidence::default();
            }
        };
        let Some(t) = state.task(task) else { return Evidence::default() };
        // A file belongs to this task's scope, or to other work that is not cancelled.
        let others: Vec<&OrgTask> = state
            .tasks
            .iter()
            .filter(|o| o.key != task && o.work.changes_files() && o.state != TaskState::Cancelled)
            .collect();
        let outside = if t.work.changes_files() {
            changed
                .iter()
                .filter(|f| !org::in_scope(f, &t.scope) && !others.iter().any(|o| org::in_scope(f, &o.scope)))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        Evidence { changed_files: changed, outside_scope: outside, checks: None }
    }

    /// The last assistant message of a session (a member's final message), and
    /// whether the journal cut it. Redacted on read (ADR 0051).
    async fn last_message(&self, session_id: Uuid) -> Option<(String, bool)> {
        let mut last = None;
        let mut after = 0;
        loop {
            let page = self
                .bus
                .read(EventFilter {
                    after_seq: Some(after),
                    session_id: Some(session_id),
                    event_types: vec!["agent.message".into()],
                    limit: 500,
                    ..Default::default()
                })
                .await
                .ok()?;
            if let Some(e) = page.last()
                && let Ok(DomainEvent::AgentMessage { text, truncated, .. }) = e.decode()
            {
                last = Some((text, truncated));
            }
            match page.last() {
                Some(e) if page.len() == 500 => after = e.seq,
                _ => break,
            }
        }
        last
    }

    /// What Core recorded of an `auto_accept` task's turn: its shell commands from
    /// the command ledger within the assignment's time (a result only from a
    /// recorded end), and whether its report claims every acceptance criterion met.
    async fn turn_checks(&self, a: &store::AssignmentRecord, report: &Value) -> org::TurnChecks {
        use org::recovery::CallState;
        let mut checks = org::TurnChecks {
            criteria_met: report["acceptance"]
                .as_array()
                .is_some_and(|l| !l.is_empty() && l.iter().all(|c| c["met"].as_bool() == Some(true))),
            ..Default::default()
        };
        let (Some(sid), Some(from)) = (a.session_id, a.started_at_ms) else { return checks };
        let until = a.ended_at_ms.unwrap_or(i64::MAX);
        let Ok(events) = crate::agents::commands::tool_events(&self.bus, sid).await else {
            // Unreadable: nothing counts as run, so the supervisor decides.
            return checks;
        };
        let events: Vec<_> =
            events.into_iter().filter(|e| e.occurred_at_ms >= from && e.occurred_at_ms <= until).collect();
        for c in crate::agents::commands::project(&events, false, now_ms()) {
            let Some(command) = c.command else {
                if org::recovery::changes_files(&c.tool)
                    && CallState::of(&c.status, c.exit_code) == CallState::Completed
                {
                    checks.changes += 1;
                }
                continue;
            };
            match CallState::of(&c.status, c.exit_code) {
                CallState::Completed => checks.ran += 1,
                CallState::Failed => {
                    checks.ran += 1;
                    checks.failed.push(command);
                }
                CallState::Unfinished => checks.unfinished += 1,
                CallState::NotRun => {}
            }
        }
        checks
    }

    /// The recovery section of `checkpoint`'s unfinished supervision turns (ADR 0059
    /// addendum), rebuilt from Core's own journal: each turn's command ledger
    /// (ADR 0051: a call's state only from its recorded end) and the messages the
    /// supervisor wrote in it. Never stored. `None` when there are none, or when
    /// the journal cannot be read (the prompt then says the turn ended).
    async fn recovery(&self, task_id: Uuid, checkpoint: &Checkpoint, workspace: &str) -> Option<String> {
        use org::recovery::UnfinishedTurn;
        use switchyard_events::redact::redact_string;
        let mut turns = Vec::new();
        let mut earlier = 0;
        for item in &checkpoint.items {
            let CheckpointItem::Unfinished { session, why, earlier: e } = item else { continue };
            earlier += *e as usize;
            let sid = *session;
            let provider = self
                .storage
                .call(move |c| switchyard_storage::sessions::get(c, sid))
                .await
                .ok()
                .and_then(|r| r.provider.as_str().parse::<AgentProvider>().ok());
            let no_exit_codes = provider
                .is_some_and(|p| switchyard_agents::command_fields_not_exposed(p).contains(&"exit_code"));
            let events = match crate::agents::commands::tool_events(&self.bus, sid).await {
                Ok(e) => e,
                Err(err) => {
                    tracing::warn!(%task_id, session = %sid, ?err, "cannot read an unfinished supervision turn");
                    return None;
                }
            };
            // The session is gone: a call without a recorded end is unfinished.
            let calls = recovery_calls(crate::agents::commands::project(&events, false, now_ms()), workspace);
            let (text, text_cut) = match self.supervision_text(sid, 0, i64::MAX, None).await {
                Ok((t, cut)) => (Some(redact_string(t)), cut),
                Err(_) => (None, false),
            };
            turns.push(UnfinishedTurn { why: why.clone(), calls, text, text_cut, no_exit_codes });
        }
        if turns.is_empty() {
            return None;
        }
        let section = org::recovery::render(&turns, earlier);
        tracing::info!(%task_id, turns = turns.len(), earlier, bytes = section.len(), "recovery section for an unfinished supervision turn");
        Some(section)
    }

    /// The member reports of `root`'s scope (ADR 0052), rebuilt from Core's
    /// own records before every supervision turn: each task's last report
    /// (claims), the command ledger of that turn's session and Git. Nothing is
    /// stored twice, so they are the same after a restart.
    /// The "Team status" section of a supervision prompt (ADR 0054): the team's
    /// state as it is now (re-read, so it reflects every turn that ended), limited
    /// to the supervisor's scope. `None` if Core's records cannot be read; the
    /// turn goes ahead without it.
    async fn team_status_section(&self, rec: &OrgRecord, scope_root: &str) -> Option<String> {
        let svc = self.clone();
        let task_id = rec.task_id;
        let root = scope_root.to_owned();
        let found = self
            .storage
            .call(move |c| {
                let Some(rec) = org_store::find(c, task_id)? else { return Ok(None) };
                let state = state_of(&rec)?;
                let facts = svc.team_facts(c, task_id, &state, now_ms())?;
                let a = org::status::assess(&state, &facts, &org::status::Thresholds::default());
                let scope = org::scope_tasks(&state, &root).into_iter().collect();
                Ok(Some(org::status::render(&a, &state, &scope, &facts.usage)))
            })
            .await;
        match found {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(%task_id, error = %e, "could not assess the team for its supervisor");
                None
            }
        }
    }

    async fn reports(&self, rec: &OrgRecord, state: &OrgState, root: &str) -> org::digest::Reports {
        use org::digest::{CommandFact, OUTPUT_TAIL, ReportDigest, report_state};
        use switchyard_events::redact::redact_string;
        let mut out = org::digest::Reports::default();
        let worked: Vec<(String, String, Uuid)> = org::scope_tasks(state, root)
            .into_iter()
            .filter_map(|k| {
                let t = state.task(&k)?;
                (t.last_turn.is_some()).then_some((k.clone(), t.owner.clone(), t.task_id?))
            })
            .collect();
        if worked.is_empty() {
            return out;
        }
        let changed = self.evidence(rec, state, root).await.changed_files;
        for (key, owner, task_id) in worked {
            let found = self
                .storage
                .call(move |c| {
                    let last = store::assignments_for_task(c, task_id)?
                        .into_iter()
                        .rfind(|a| a.step_key.as_deref().is_some_and(|k| k.starts_with("org:")));
                    let Some(a) = last else { return Ok(None) };
                    let report = store::messages_for_task(c, task_id)?
                        .into_iter()
                        .rev()
                        .find(|m| {
                            m.assignment_id == Some(a.id)
                                && m.sender == "agent"
                                && m.payload.get("report").is_some()
                        })
                        .map(|m| m.payload["report"].clone());
                    Ok(Some((a.session_id, a.provider, report)))
                })
                .await;
            let Ok(Some((session, provider, report))) = found else { continue };
            // Reports are redacted when stored (ADR 0051); older ones are redacted here,
            // because the digest reaches a prompt and a file.
            let report = report
                .map(|mut v| {
                    switchyard_events::redact::redact_json(&mut v);
                    v
                })
                .and_then(|v| serde_json::from_value::<switchyard_tasks::Report>(v).ok());
            let mut commands = Vec::new();
            if let Some(sid) = session
                && let Ok(events) = crate::agents::commands::tool_events(&self.bus, sid).await
            {
                commands = crate::agents::commands::project(&events, false, now_ms())
                    .into_iter()
                    .map(|c| {
                        let failed = c.status == "failed" || c.exit_code.is_some_and(|e| e != 0);
                        // Only a failed command's output, from its end: stderr when the
                        // provider reports it, else the output. The journal redacts on
                        // read (ADR 0051); redacted again because it reaches a prompt.
                        let output_tail = failed
                            .then(|| {
                                let stderr = c.stderr.as_deref().filter(|e| !e.trim().is_empty());
                                match stderr {
                                    Some(e) => org::digest::output_tail(
                                        "stderr",
                                        &redact_string(e.to_owned()),
                                        false,
                                        OUTPUT_TAIL,
                                    ),
                                    None => org::digest::output_tail(
                                        "output",
                                        &redact_string(c.output.clone().unwrap_or_default()),
                                        c.output_truncated,
                                        OUTPUT_TAIL,
                                    ),
                                }
                            })
                            .flatten();
                        CommandFact {
                            command: c.command.unwrap_or_else(|| c.tool.clone()),
                            status: c.status,
                            exit_code: c.exit_code,
                            duration_ms: c.duration_ms,
                            output_tail,
                        }
                    })
                    .collect();
            }
            let final_message = match session {
                Some(sid) => self.last_message(sid).await.and_then(|(text, cut)| {
                    org::digest::final_message(&redact_string(text), cut, org::digest::FINAL_MESSAGE_MAX)
                }),
                None => None,
            };
            let not_exposed = provider
                .parse::<AgentProvider>()
                .map(|p| {
                    switchyard_agents::command_fields_not_exposed(p).iter().map(|s| (*s).to_owned()).collect()
                })
                .unwrap_or_default();
            let digest = ReportDigest {
                task: key.clone(),
                owner,
                state: report_state(state, &key),
                report,
                commands,
                not_exposed,
                changed_files: changed.clone(),
                final_message,
            };
            out.digests.insert(key, digest);
        }
        out
    }

    // --- the driver ----------------------------------------------------------------

    async fn org_of_session(
        &self,
        session_id: Uuid,
    ) -> Option<(OrgRecord, OrgState, Option<store::AssignmentRecord>)> {
        let found = self
            .storage
            .call(move |c| {
                if let Some(a) = store::active_assignment_for_session(c, session_id)?
                    && let Some(rec) = org_store::for_task(c, a.task_id)?
                {
                    let state = state_of(&rec)?;
                    return Ok(Some((rec, state, Some(a))));
                }
                for rec in org_store::active(c)? {
                    let state = state_of(&rec)?;
                    if state.sessions.values().any(|s| *s == session_id) {
                        return Ok(Some((rec, state, None)));
                    }
                }
                Ok(None)
            })
            .await;
        found.ok().flatten()
    }

    async fn react_org(&self, e: &EventEnvelope, monitor: &Monitor) {
        let Ok(event) = e.decode() else { return };
        let seq = e.seq;
        match &event {
            DomainEvent::AgentTurnCompleted { .. }
            | DomainEvent::AgentExited { .. }
            | DomainEvent::AgentFailed { .. } => {
                let result = match &event {
                    DomainEvent::AgentTurnCompleted { result, .. } => result.clone(),
                    _ => None,
                };
                let Some(session) = e.context.session_id else { return };
                let Some((rec, state, assignment)) = self.org_of_session(session).await else { return };
                if seq <= rec.last_event_seq {
                    return;
                }
                // Usage is not passed along here: Core reads it from the journal
                // before every decision (ADR 0053), whichever turn it was.
                if assignment.is_some() {
                    return;
                }
                let Activity::Supervising { checkpoint } = &state.activity else { return };
                if state.sessions.get(&checkpoint.supervisor) != Some(&session) {
                    return;
                }
                let input = match &event {
                    DomainEvent::AgentTurnCompleted {
                        interrupted: false,
                        success: false,
                        reason,
                        failure,
                        ..
                    } if !self
                        .supervision_text(session, state.turn_after_seq, seq, result.clone())
                        .await
                        .is_ok_and(|(t, _)| t.contains(org::FENCE)) =>
                    {
                        // The turn failed before it decided anything (a usage limit, an
                        // API error): not a badly written directive.
                        let why = reason
                            .as_deref()
                            .map(|r| r.trim_start_matches("failed: ").to_owned())
                            .unwrap_or_else(|| "no reason given".into());
                        // What the provider said (ADR 0049): a limit to wait for, or
                        // what only the user can fix.
                        let setback = match failure {
                            Some(f) => self.setback_for(session, f).await,
                            None => None,
                        };
                        Input::SupervisionFailed {
                            agent: checkpoint.supervisor.clone(),
                            reason: why,
                            now_ms: now_ms(),
                            setback,
                        }
                    }
                    DomainEvent::AgentTurnCompleted { interrupted: false, .. } => {
                        let (text, cut_off) =
                            match self.supervision_text(session, state.turn_after_seq, seq, result).await {
                                Ok(t) => t,
                                Err(err) => {
                                    tracing::error!(?err, "cannot read a supervision turn");
                                    return;
                                }
                            };
                        self.supervised_input(&rec, &state, &checkpoint.supervisor, &text, cut_off).await
                    }
                    DomainEvent::AgentTurnCompleted { .. } => {
                        Input::Interrupted { reason: "the supervision turn was interrupted".into() }
                    }
                    DomainEvent::AgentExited { stop_requested: true, .. } => return,
                    DomainEvent::AgentExited { final_state, .. } => Input::Interrupted {
                        reason: format!("the supervisor's session ended ({final_state})"),
                    },
                    DomainEvent::AgentFailed { reason, .. } => {
                        Input::Interrupted { reason: format!("the supervisor's session failed ({reason})") }
                    }
                    _ => return,
                };
                if let Err(err) = self.apply_org_stopping(rec.task_id, input, seq, session).await {
                    tracing::error!(?err, "cannot apply a supervision turn");
                }
            }
            DomainEvent::AgentToolStarted { tool_name, input, .. }
            | DomainEvent::AgentPermissionRequested { tool_name, input, .. } => {
                let Some(session) = e.context.session_id else { return };
                let Some((rec, state, Some(a))) = self.org_of_session(session).await else { return };
                let Some(t) = state.task_by_id(a.task_id) else { return };
                if !matches!(&state.activity, Activity::Working { task, interrupting: false, .. } if *task == t.key)
                    || !t.work.changes_files()
                {
                    return;
                }
                let Ok(w) = self.workspaces.record(rec.workspace_id).await else { return };
                let outside: Vec<String> = changed_paths(tool_name, input, &w.path)
                    .into_iter()
                    .filter(|p| !org::in_scope(p, &t.scope))
                    .collect();
                if !outside.is_empty() {
                    let input = Input::Observed {
                        task: t.key.clone(),
                        observation: Observation::OutsideScope { paths: outside },
                    };
                    if let Err(err) = self.apply_org(rec.task_id, input, None).await {
                        tracing::error!(?err, "cannot record an observation");
                    }
                }
            }
            // A command that ran and exited non-zero has an exit code: its result is
            // evidence (a failing test, a probe), not a failed tool operation, and it
            // does not count toward the limit (ADR 0036 addendum).
            DomainEvent::AgentToolFailed { rejected: false, detail, .. }
                if org::counts_as_tool_failure(detail.exit_code) =>
            {
                let Some(session) = e.context.session_id else { return };
                let Some((rec, state, Some(a))) = self.org_of_session(session).await else { return };
                let Some(t) = state.task_by_id(a.task_id) else { return };
                let n = monitor.count(a.id);
                if n == MAX_TOOL_FAILURES {
                    let input = Input::Observed {
                        task: t.key.clone(),
                        observation: Observation::RepeatedFailures { count: n },
                    };
                    let _ = self.apply_org(rec.task_id, input, None).await;
                }
            }
            DomainEvent::TaskAssignmentEnded { assignment_id, status, outcome } => {
                let id = *assignment_id;
                let found = self
                    .storage
                    .call(move |c| {
                        let a = store::get_assignment(c, id)?;
                        let Some(rec) = org_store::for_task(c, a.task_id)? else { return Ok(None) };
                        let summary = store::messages_for_task(c, a.task_id)?
                            .into_iter()
                            .rev()
                            .find(|m| m.assignment_id == Some(a.id) && m.sender == "agent")
                            .map(|m| m.payload["report"].clone());
                        Ok(Some((a, rec, summary)))
                    })
                    .await;
                let Ok(Some((a, rec, report))) = found else { return };
                if seq <= rec.last_event_seq || !a.step_key.as_deref().is_some_and(|k| k.starts_with("org:"))
                {
                    return;
                }
                // Core's own hand-off after a question or an unusable turn: that turn
                // was already given to the organization; counting it again would
                // fail the next turn of the same task before it starts.
                if status == "cancelled" && outcome.as_deref() == Some(HANDED_OFF) {
                    return;
                }
                let Ok(state) = state_of(&rec) else { return };
                let Some(t) = state.task_by_id(a.task_id) else { return };
                if !matches!(&state.activity, Activity::Working { task, .. } if *task == t.key) {
                    return;
                }
                let report = report.unwrap_or(Value::Null);
                let summary = report["summary"].as_str().unwrap_or("no summary").to_owned();
                let outcome = outcome.clone().unwrap_or_default();
                let interrupting = matches!(&state.activity, Activity::Working { interrupting: true, .. });
                let worker = match status.as_str() {
                    "reported" if outcome == "blocker" => WorkerOutcome::Blocker { summary },
                    "reported" if outcome == "reported: proposal" => WorkerOutcome::Challenge {
                        summary,
                        details: report["details"].as_str().map(str::to_owned),
                    },
                    "reported" if outcome.starts_with("review: ") => {
                        let result = match outcome.trim_start_matches("review: ") {
                            "approved" => ReviewResult::Approved,
                            "changes_requested" => ReviewResult::ChangesRequested,
                            "rejected" => ReviewResult::Rejected,
                            _ => ReviewResult::Blocked,
                        };
                        WorkerOutcome::Reviewed { result, summary }
                    }
                    "reported" => WorkerOutcome::Delivered { summary },
                    "cancelled" if interrupting => WorkerOutcome::Interrupted { reason: outcome },
                    // The turn failed before the agent could report (`reactor.rs::on_turn`):
                    // its provider, not a round of work.
                    _ if outcome.starts_with(super::reactor::TURN_FAILED) => WorkerOutcome::TurnFailed {
                        reason: outcome.clone(),
                        setback: self.setback_of(&a).await,
                    },
                    _ => WorkerOutcome::Failed { reason: outcome },
                };
                let mut evidence = self.evidence(&rec, &state, &t.key).await;
                // The turn's own commands, file changes and claims: for a task its
                // supervisor lets Core accept, and for implementation work that may
                // only have described itself (ADR 0063, `org::plan_only`).
                if status == "reported" && (t.auto_accept || t.work.role() == Some(Role::Implement)) {
                    evidence.checks = Some(Box::new(self.turn_checks(&a, &report).await));
                }
                // The report state shows a report block that lacks detail (ADR 0052).
                let report_incomplete = status == "reported"
                    && serde_json::from_value::<switchyard_tasks::Report>(report.clone())
                        .is_ok_and(|r| !org::digest::report_gaps(&r).is_empty());
                let input = Input::Worked {
                    task: t.key.clone(),
                    outcome: worker,
                    evidence,
                    report_incomplete,
                    now_ms: now_ms(),
                };
                if let Err(err) = self.apply_org(rec.task_id, input, Some(seq)).await {
                    tracing::error!(?err, "cannot apply a work turn");
                }
            }
            DomainEvent::TaskMessageRecorded { kind, sender, assignment_id: Some(id), summary, .. }
                if (kind == "info_request" && sender == "agent")
                    || (kind == "malformed_report" && sender == "core") =>
            {
                let id = *id;
                let found = self
                    .storage
                    .call(move |c| {
                        let a = store::get_assignment(c, id)?;
                        Ok(org_store::for_task(c, a.task_id)?.map(|r| (a, r)))
                    })
                    .await;
                let Ok(Some((a, rec))) = found else { return };
                if seq <= rec.last_event_seq
                    || a.status != AssignmentStatus::Active
                    || !a.step_key.as_deref().is_some_and(|k| k.starts_with("org:"))
                {
                    return;
                }
                let Ok(state) = state_of(&rec) else { return };
                let Some(t) = state.task_by_id(a.task_id) else { return };
                let text = summary.clone().unwrap_or_else(|| "no details".into());
                let outcome = if kind == "info_request" {
                    WorkerOutcome::Question { summary: text }
                } else if super::reactor::is_missing_report(&text) {
                    // No block at all is not an unusable report (ADR 0052).
                    WorkerOutcome::Failed { reason: format!("{}: {text}", org::digest::NO_REPORT_PREFIX) }
                } else {
                    WorkerOutcome::Failed { reason: format!("{}: {text}", org::digest::UNUSABLE_PREFIX) }
                };
                let evidence = self.evidence(&rec, &state, &t.key).await;
                // The turn is over for the organization: free the workspace (and the
                // task) first, so the next step never starts beside a session that is
                // still stopping. The cancellation's own event comes later and finds
                // the organization moved on.
                let _ = self.cancel_assignment(a.id, Some(HANDED_OFF.into()), ACTOR.into()).await;
                let input = Input::Worked {
                    task: t.key.clone(),
                    outcome,
                    evidence,
                    report_incomplete: false,
                    now_ms: now_ms(),
                };
                if let Err(err) = self.apply_org(rec.task_id, input, Some(seq)).await {
                    tracing::error!(?err, "cannot apply a work turn");
                }
            }
            DomainEvent::TaskStatusChanged { to, .. } if matches!(to.as_str(), "cancelled" | "failed") => {
                let Some(task) = e.context.task_id else { return };
                let found = self.storage.call(move |c| org_store::find(c, task)).await;
                let Ok(Some(rec)) = found else {
                    // One of an organization's own tasks, closed by the user.
                    let owner = self
                        .storage
                        .call(move |c| {
                            for rec in org_store::active(c)? {
                                let state = state_of(&rec)?;
                                if let Some(t) = state.task_by_id(task) {
                                    return Ok(Some((rec, t.key.clone())));
                                }
                            }
                            Ok(None)
                        })
                        .await;
                    let Ok(Some((rec, key))) = owner else { return };
                    if seq <= rec.last_event_seq {
                        return;
                    }
                    let input = Input::TaskClosed { task: key, status: to.clone(), now_ms: now_ms() };
                    if let Err(err) = self.apply_org(rec.task_id, input, Some(seq)).await {
                        tracing::warn!(?err, "organization did not take a closed subtask");
                    }
                    return;
                };
                if seq <= rec.last_event_seq
                    || !matches!(rec.status.as_str(), "running" | "waiting" | "paused")
                {
                    return;
                }
                let _ = self
                    .apply_org(
                        rec.task_id,
                        Input::Cancel { reason: format!("the objective's task was {to}") },
                        Some(seq),
                    )
                    .await;
            }
            _ => {}
        }
    }

    /// Applies a supervision result and stops the supervisor's session before
    /// anything else runs in the workspace.
    async fn apply_org_stopping(
        &self,
        task_id: Uuid,
        input: Input,
        seq: i64,
        session: Uuid,
    ) -> Result<(), ProtocolError> {
        let lock = self.workflow_lock(task_id);
        let guard = lock.lock().await;
        let f = commit_checked(&self.storage, &self.bus, move |tx| {
            let mut drafts = Vec::new();
            if !org_store::advance_seq(tx, task_id, seq)? {
                return Ok(Ok((None, drafts)));
            }
            let f = check!(decide_in_tx(tx, task_id, &input, Some(seq), now_ms(), &mut drafts)?);
            Ok(Ok((f, drafts)))
        })
        .await?;
        drop(guard);
        let mut f = f.unwrap_or(Followup {
            action: Action::None,
            assignment: None,
            stop_session: None,
            paused: None,
        });
        f.stop_session = Some(session);
        self.perform_org(task_id, f);
        Ok(())
    }

    /// At startup: a turn that was running when Core stopped did not survive.
    /// The organization waits for the user (agents are never restarted
    /// automatically); this runs before the journal replay, so a replayed end
    /// of that turn finds nothing running and changes nothing.
    async fn recover_orgs(&self) {
        let active = match self.storage.call(|c| org_store::active(c)).await {
            Ok(a) => a,
            Err(err) => {
                tracing::error!(?err, "cannot read organizations to recover");
                return;
            }
        };
        for rec in active {
            let Ok(state) = state_of(&rec) else { continue };
            // ADR 0058: a restart keeps a paused team paused.
            if state.status == OrgStatus::Paused {
                let _ = self.gate.close(rec.task_id);
            }
            if state.activity != Activity::Idle {
                tracing::info!(task = %rec.task_id, "an organization's turn was interrupted by a restart");
                let input = Input::Interrupted { reason: "Core restarted while a turn was running".into() };
                if let Err(err) = self.apply_org(rec.task_id, input, None).await {
                    tracing::error!(?err, "cannot record an interrupted organization turn");
                }
            }
        }
    }

    /// Delivery sends the finished objective back to the organization (for
    /// example after a failed validation): the workflow leaves its delivery
    /// stage and the lead supervisor continues with `note`. The open
    /// integration stays and is adopted when the organization finishes again.
    pub(super) async fn reopen_organization(
        &self,
        task_id: Uuid,
        note: Option<String>,
        actor: String,
    ) -> Result<WorkflowInfo, ProtocolError> {
        let text = note.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| {
            "The delivery needs another round: check the integration's blockers and validation.".into()
        });
        let lock = self.workflow_lock(task_id);
        let guard = lock.lock().await;
        let f = commit_checked(&self.storage, &self.bus, move |tx| {
            let now = now_ms();
            let mut drafts = Vec::new();
            let w = wf_store::get_workflow(tx, task_id)?;
            let wstate: WorkflowState = serde_json::from_value(w.state.clone()).map_err(corrupt)?;
            if wstate.stage != Some(Stage::Delivery) || wstate.status.is_final() {
                return Ok(Err(invalid_state("the organization is not delivering; nothing to send back")));
            }
            let reason = format!("sent back by {actor}: {text}");
            let back = WorkflowState {
                status: WorkflowStatus::Running,
                reason: Some(reason.clone()),
                ..Default::default()
            };
            let value = serde_json::to_value(&back).map_err(corrupt)?;
            wf_store::update_workflow(
                tx,
                task_id,
                w.revision,
                &wf_store::WorkflowUpdate {
                    status: "running",
                    stage: None,
                    step_key: None,
                    reason: Some(&reason),
                    state: &value,
                    workspace_id: None,
                    ended: false,
                },
                now,
            )?;
            let root = store::get_task(tx, task_id)?;
            if root.status == TaskStatus::AwaitingReview {
                check!(set_status(
                    tx,
                    task_id,
                    TaskStatus::InProgress,
                    Some("sent back to the organization".into()),
                    None,
                    None,
                    now,
                    &mut drafts
                )?);
            }
            drafts.push(draft(DomainEvent::WorkflowResumed { by: actor.clone() }, &task_context(&root))?);
            let f = check!(decide_in_tx(
                tx,
                task_id,
                &Input::Reopen { text: text.clone(), now_ms: now },
                None,
                now,
                &mut drafts
            )?);
            Ok(Ok((f, drafts)))
        })
        .await?;
        drop(guard);
        if let Some(f) = f {
            self.perform_org(task_id, f);
        }
        self.workflow_required(task_id).await
    }

    // --- operator inputs -------------------------------------------------------------

    /// Pause means stop (ADR 0058). When this returns, the team is stored as
    /// paused, its gate is closed, and every session of it Core knows of is
    /// halted: Core sends it nothing more, denies every permission request it
    /// makes and has cancelled its pending approvals. Stopping the processes
    /// (interrupt, then kill after a grace period) continues in the background;
    /// the team shows as interrupting until they are gone. A running member's
    /// turn ends as interrupted and goes to its supervisor on Resume; nothing
    /// interrupted runs again by itself.
    pub(super) async fn pause_team(&self, task_id: Uuid) -> Result<(), ProtocolError> {
        self.org_operator(task_id, Input::Pause).await?;
        let found = self
            .storage
            .call(move |c| {
                let rec = org_store::get(c, task_id)?;
                let state = state_of(&rec)?;
                let mut known: Vec<Uuid> = state.sessions.values().copied().collect();
                for t in state.tasks.iter().filter_map(|t| t.task_id) {
                    if let Some(a) = store::open_assignment(c, t)?
                        && let Some(s) = a.session_id
                    {
                        known.push(s);
                    }
                }
                Ok((state, known))
            })
            .await
            .map_err(errors::storage)?;
        let (state, known) = found;
        if state.status != OrgStatus::Paused {
            // Nothing to pause (finished, or waiting for the user's answer).
            return Ok(());
        }
        // Every session the gate took when it closed: committing the pause
        // above already closed it (`perform_org`), and the sessions registered
        // then (goal checks and diagnoses included) are kept as halting, so
        // they are read from there, not from this (empty) second close.
        let _ = self.gate.close(task_id);
        let mut sessions = self.gate.halting(task_id);
        for s in known {
            if !sessions.contains(&s) {
                sessions.push(s);
            }
        }
        let mut live = Vec::new();
        for s in &sessions {
            if self.agents.halt(*s, "the team was paused").await {
                live.push(*s);
            }
        }
        self.gate.halting_add(task_id, &live);
        let working = match &state.activity {
            Activity::Working { task, .. } => Some(task.clone()),
            _ => None,
        };
        let supervising = matches!(state.activity, Activity::Supervising { .. });
        let svc = self.clone();
        tokio::spawn(async move {
            // The member's assignment ends as interrupted (its session stops with it).
            if let Some(key) = working
                && let Err(e) = svc.interrupt_work(task_id, &key, super::PAUSED_BY_USER).await
            {
                tracing::warn!(%task_id, %e, "a paused team's work turn could not be ended");
            }
            let mut stops = tokio::task::JoinSet::new();
            for s in live {
                let svc = svc.clone();
                stops.spawn(async move { svc.stop_session(s).await });
            }
            while stops.join_next().await.is_some() {}
            // A supervisor stopped this way reports no interrupted turn of its own
            // (its exit is a requested stop): settle the turn here. Idempotent:
            // nothing changes if the turn already ended.
            if supervising {
                let input = Input::Interrupted { reason: super::PAUSED_BY_USER.into() };
                if let Err(err) = svc.apply_org(task_id, input, None).await {
                    tracing::error!(?err, "cannot settle a paused supervision turn");
                }
            }
            svc.pause_completed(task_id).await;
        });
        Ok(())
    }

    /// Records that a paused team is fully paused (ADR 0058): every session
    /// the pause halted has exited. Journaled once per pause, only while the
    /// team is still paused and no halted session has a process; until then
    /// the team is `pausing`.
    async fn pause_completed(&self, task_id: Uuid) {
        let halted = self.gate.halting(task_id);
        if !self.gate.is_closed(task_id) || halted.iter().any(|s| self.agents.is_attached(*s)) {
            return;
        }
        let stopped = u32::try_from(halted.len()).unwrap_or(u32::MAX);
        let recorded = commit_checked(&self.storage, &self.bus, move |tx| {
            let rec = org_store::get(tx, task_id)?;
            if state_of(&rec)?.status != OrgStatus::Paused {
                return Ok(Ok(((), Vec::new())));
            }
            let t = store::get_task(tx, task_id)?;
            let d = draft(DomainEvent::OrganizationPauseCompleted { stopped }, &task_context(&t))?;
            Ok(Ok(((), vec![d])))
        })
        .await;
        if let Err(err) = recorded {
            tracing::warn!(%task_id, ?err, "cannot record that a team is fully paused");
        }
    }

    /// The team is stored as paused, but sessions its pause halted still have
    /// a process (ADR 0058): every view shows it as `pausing`.
    pub(super) fn is_pausing(&self, task_id: Uuid) -> bool {
        self.interrupting(task_id) > 0
    }

    /// How many of a paused team's sessions are still being stopped (ADR 0058).
    pub(super) fn interrupting(&self, task_id: Uuid) -> u32 {
        let n = self.gate.halting(task_id).into_iter().filter(|s| self.agents.is_attached(*s)).count();
        u32::try_from(n).unwrap_or(u32::MAX)
    }

    pub(super) async fn org_operator(&self, task_id: Uuid, input: Input) -> Result<(), ProtocolError> {
        let rec = self.storage.call(move |c| org_store::get(c, task_id)).await.map_err(errors::storage)?;
        let state = state_of(&rec).map_err(errors::storage)?;
        org::decide(&state, &input).map_err(|e| invalid_state(e.to_string()))?;
        self.apply_org(task_id, input, None).await
    }

    /// Feeds the organization every one of its tasks whose M6 task the user
    /// closed (cancelled or failed) while it still counts it open. `true` if any.
    pub(super) async fn org_catch_up_closed(&self, task_id: Uuid) -> Result<bool, ProtocolError> {
        let closed = self
            .storage
            .call(move |c| {
                let rec = org_store::get(c, task_id)?;
                let state = state_of(&rec)?;
                let mut out = Vec::new();
                for t in &state.tasks {
                    let (Some(id), false, Some(_)) = (t.task_id, t.state.is_final(), t.parent.as_ref())
                    else {
                        continue;
                    };
                    let m6 = store::get_task(c, id)?;
                    if matches!(m6.status, TaskStatus::Cancelled | TaskStatus::Failed) {
                        out.push((t.key.clone(), m6.status.to_string()));
                    }
                }
                Ok(out)
            })
            .await
            .map_err(errors::storage)?;
        let any = !closed.is_empty();
        for (task, status) in closed {
            self.apply_org(task_id, Input::TaskClosed { task, status, now_ms: now_ms() }, None).await?;
        }
        Ok(any)
    }

    /// The user approves or declines work the lead proposed outside the agreed scope.
    pub async fn decide_scope(
        &self,
        task_id: Uuid,
        key: String,
        approve: bool,
    ) -> Result<Option<OrganizationInfo>, ProtocolError> {
        self.org_operator(task_id, Input::ScopeDecision { key, approve, now_ms: now_ms() }).await?;
        self.organization(task_id).await
    }

    /// The user's own intervention (ADR 0055): their request authorizes it.
    pub async fn intervene(
        &self,
        task_id: Uuid,
        kind: org::intervene::Kind,
        key: String,
        to: Option<String>,
        reason: Option<String>,
    ) -> Result<Option<OrganizationInfo>, ProtocolError> {
        let reason = reason.map(|r| r.trim().to_owned()).filter(|r| !r.is_empty());
        if reason.as_ref().is_some_and(|r| r.chars().count() > 2000) {
            return Err(invalid_params("the reason must be at most 2000 characters"));
        }
        let request = org::intervene::Request {
            kind,
            task: key,
            to,
            reason: reason.unwrap_or_else(|| "the user's decision".into()),
            evidence: Vec::new(),
            condition: None,
            by: org::intervene::Requester::User,
        };
        self.org_operator(task_id, Input::Intervene { request, now_ms: now_ms() }).await?;
        self.organization(task_id).await
    }

    /// The user changes one team's budget (ADR 0057): the request is the
    /// authorization, bound to the budget revision the user saw.
    pub async fn set_budget(
        &self,
        task_id: Uuid,
        max_cost_usd: Option<f64>,
        max_tokens: Option<u64>,
        expected_revision: u32,
    ) -> Result<Option<OrganizationInfo>, ProtocolError> {
        self.org_operator(
            task_id,
            Input::SetBudget { max_cost_usd, max_tokens, expected_revision, now_ms: now_ms() },
        )
        .await?;
        self.organization(task_id).await
    }

    /// The user approves or declines a proposed intervention (ADR 0055).
    pub async fn decide_intervention(
        &self,
        task_id: Uuid,
        id: u32,
        approve: bool,
    ) -> Result<Option<OrganizationInfo>, ProtocolError> {
        self.org_operator(task_id, Input::DecideIntervention { id, approve, now_ms: now_ms() }).await?;
        self.organization(task_id).await
    }

    pub async fn answer_organization(
        &self,
        task_id: Uuid,
        text: String,
    ) -> Result<Option<OrganizationInfo>, ProtocolError> {
        let text = text.trim().to_owned();
        if text.is_empty() || text.chars().count() > 4000 {
            return Err(invalid_params("the answer must be 1 to 4000 characters"));
        }
        self.org_operator(task_id, Input::Answer { text, now_ms: now_ms() }).await?;
        self.organization(task_id).await
    }

    /// The user's message to the lead supervisor (a stopped team continues with it).
    pub async fn instruct_organization(
        &self,
        task_id: Uuid,
        text: String,
    ) -> Result<Option<OrganizationInfo>, ProtocolError> {
        let text = text.trim().to_owned();
        if text.is_empty() || text.chars().count() > 4000 {
            return Err(invalid_params("the message must be 1 to 4000 characters"));
        }
        self.org_operator(task_id, Input::Instruct { text, now_ms: now_ms() }).await?;
        self.organization(task_id).await
    }

    pub async fn organization(&self, task_id: Uuid) -> Result<Option<OrganizationInfo>, ProtocolError> {
        let svc = self.clone();
        let found = self
            .storage
            .call(move |c| {
                let Some(rec) = org_store::find(c, task_id)? else { return Ok(None) };
                let mut state = state_of(&rec)?;
                let entries = org::current(&entries_of(c, task_id)?);
                let created: BTreeMap<i64, i64> =
                    org_store::context(c, task_id)?.into_iter().map(|r| (r.seq, r.created_at_ms)).collect();
                // The current account, not the one of the last decision: the
                // budget figures and the status below use it too (ADR 0057).
                let b = super::usage::breakdown(c, task_id)?;
                state.set_usage(b.total.clone());
                let mut info = info(&rec, &state, &entries, &created);
                info.usage.breakdown = Some(b);
                // ADR 0054: the team's picture, from the same facts the lead gets.
                let facts = svc.team_facts(c, task_id, &state, now_ms())?;
                info.team_status =
                    Some(org::status::assess(&state, &facts, &org::status::Thresholds::default()));
                Ok(Some((info, state)))
            })
            .await
            .map_err(errors::storage)?;
        let Some((mut info, state)) = found else { return Ok(None) };
        info.goal_keeper = Some(self.goal_keeper(task_id, &state).await);
        info.interrupting = self.interrupting(task_id);
        if info.status == "paused" && info.interrupting > 0 {
            info.status = "pausing".into();
        }
        Ok(Some(info))
    }
}

fn info(
    rec: &OrgRecord,
    s: &OrgState,
    entries: &[ContextEntry],
    created: &BTreeMap<i64, i64>,
) -> OrganizationInfo {
    let activity = match &s.activity {
        Activity::Idle => OrgActivity { kind: "idle".into(), agent: None, task: None, items: Vec::new() },
        Activity::Supervising { checkpoint } => OrgActivity {
            kind: "supervising".into(),
            agent: Some(checkpoint.supervisor.clone()),
            task: Some(checkpoint.task.clone()),
            items: checkpoint.items.iter().map(item_label).collect(),
        },
        Activity::Working { task, agent, .. } => OrgActivity {
            kind: "working".into(),
            agent: Some(agent.clone()),
            task: Some(task.clone()),
            items: Vec::new(),
        },
    };
    OrganizationInfo {
        task_id: rec.task_id,
        workspace_id: rec.workspace_id,
        status: s.status.as_str().into(),
        reason: s.reason.clone(),
        agents: s
            .agents
            .iter()
            .map(|a| OrgAgentInfo {
                id: a.id,
                key: a.key.clone(),
                title: a.title.clone(),
                kind: a.kind.as_str().into(),
                reports_to: a.reports_to.clone(),
                responsibility: a.responsibility.clone(),
                scope: a.scope.clone(),
                capabilities: a.capabilities.clone(),
                provider: a.provider.clone(),
                model: a.model.clone(),
                selection: a.selection.clone(),
                status: a.status.as_str().into(),
                created_by: a.created_by.clone(),
                depth: a.depth,
            })
            .collect(),
        tasks: s
            .tasks
            .iter()
            .map(|t| (t, org::intervene::user_options(s, &t.key)))
            .map(|(t, (actions, reassign_to))| OrgTaskInfo {
                key: t.key.clone(),
                task_id: t.task_id,
                title: t.title.clone(),
                description: t.description.clone(),
                work: t.work.as_str().into(),
                parent: t.parent.clone(),
                owner: t.owner.clone(),
                scope: t.scope.clone(),
                acceptance: t.acceptance.clone(),
                depends_on: t.depends_on.clone(),
                state: t.state.as_str().into(),
                corrections: t.corrections,
                summary: t.summary.clone(),
                created_by: t.created_by.clone(),
                report_state: org::digest::report_state(s, &t.key).code().into(),
                retries: t.retries,
                actions,
                reassign_to,
            })
            .collect(),
        activity,
        queued_checkpoints: s.queue.len() as u32,
        limits: serde_json::to_value(&s.limits).unwrap_or(Value::Null),
        usage: OrgUsage {
            supervision_turns: s.supervision_turns,
            max_supervision_turns: s.supervision_turn_budget(),
            agents: s.agents.len() as u32,
            max_agents: s.limits.max_agents,
            tasks: s.tasks.len() as u32,
            max_tasks: s.limits.max_tasks,
            cost_usd: s.cost_usd,
            tokens: s.tokens,
            breakdown: None,
            budget_revision: s.budget_revision,
            budget_spent: s.spent_budget().is_some(),
            tokens_percent: s.budget_use().tokens_percent,
            cost_percent: s.budget_use().cost_percent,
        },
        question: s.question_from.as_ref().and_then(|_| s.reason.clone()),
        question_from: s.question_from.clone(),
        context: entries
            .iter()
            .map(|e| OrgContextEntry {
                seq: e.seq,
                kind: e.kind.as_str().into(),
                status: e.status.as_str().into(),
                text: e.text.clone(),
                task: e.task.clone(),
                source: e.source.clone(),
                supersedes: e.supersedes,
                created_at_ms: created.get(&e.seq).copied().unwrap_or(0),
            })
            .collect(),
        final_summary: s.final_summary.clone(),
        goal: s.goal.as_ref().and_then(|g| serde_json::to_value(g).ok()),
        turns_since_progress: s.turns_since_progress,
        goal_keeper: None,
        team_status: None,
        interventions: s.interventions.clone(),
        interrupting: 0,
        created_at_ms: rec.created_at_ms,
        updated_at_ms: rec.updated_at_ms,
    }
}

/// Decides on `input` for the organization of `task_id` inside `tx` and
/// writes everything the decision implies. `None` when nothing changed.
fn decide_in_tx(
    tx: &Connection,
    task_id: Uuid,
    input: &Input,
    _seq: Option<i64>,
    now: i64,
    drafts: &mut Vec<EventDraft>,
) -> Checked<Option<Followup>> {
    let rec = org_store::get(tx, task_id)?;
    let stored = state_of(&rec)?;
    // ADR 0053: the decision sees every turn the journal has, a failed or
    // interrupted lead turn included, before it can start more work.
    let mut state = stored.clone();
    state.set_usage(super::usage::breakdown(tx, task_id)?.total);
    let mut d = match org::decide(&state, input) {
        Ok(d) => d,
        Err(e) => return Ok(Err(invalid_state(e.to_string()))),
    };
    let usage_only = {
        let mut same = d.state.clone();
        same.tokens = stored.tokens;
        same.cost_usd = stored.cost_usd;
        same.usage = stored.usage.clone();
        same == stored
    };
    // A change of usage alone is not a decision: it is not written, so it does
    // not move the record's update time (the watchdog's idle clock).
    if usage_only && d.action == Action::None && d.changes.is_empty() && d.context.is_empty() {
        return Ok(Ok(None));
    }
    let root = store::get_task(tx, task_id)?;
    let ctx = task_context(&root);
    let by = |key: &str| format!("{ACTOR}:{key}");
    let author = match input {
        Input::Supervised { agent, .. } => agent.clone(),
        _ => "core".into(),
    };
    let supervisor_session = match input {
        Input::Supervised { agent, .. } => state.sessions.get(agent).copied(),
        _ => None,
    };
    // New agents.
    for c in &d.changes {
        if let Change::AgentAdded { key } = c
            && let Some(a) = d.state.agent(key)
        {
            drafts.push(draft(
                DomainEvent::OrganizationAgentAdded {
                    agent_id: a.id,
                    key: a.key.clone(),
                    title: a.title.clone(),
                    kind: a.kind.as_str().into(),
                    reports_to: a.reports_to.clone(),
                    provider: a.provider.clone(),
                    model: a.model.clone(),
                    selection: a.selection.clone(),
                    added_by: a.created_by.clone(),
                },
                &ctx,
            )?);
        }
    }
    // New subtasks: proposals on their coordination task, decided by Core.
    if !d.created_tasks.is_empty() {
        let summary = match input {
            Input::Supervised { directive: Ok(dir), .. } => dir.summary.clone(),
            _ => String::new(),
        };
        let mut by_parent: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for k in &d.created_tasks {
            let parent = d.state.task(k).and_then(|t| t.parent.clone()).unwrap_or_else(|| org::ROOT.into());
            by_parent.entry(parent).or_default().push(k.clone());
        }
        for (parent_key, keys) in by_parent {
            let Some(parent_id) = d.state.task(&parent_key).and_then(|t| t.task_id) else {
                return Ok(Err(invalid_state(format!("coordination task {parent_key} has no task"))));
            };
            let parent = store::get_task(tx, parent_id)?;
            let m = new_message(
                &parent,
                None,
                MessageKind::DelegationRequest,
                "agent",
                supervisor_session,
                "task",
                json!({ "by": by(&author), "summary": summary, "tasks": keys }),
                None,
                "recorded",
                now,
            );
            record_message(
                tx,
                &parent,
                &m,
                Some(&format!("{} delegated {} task(s)", author, keys.len())),
                drafts,
            )?;
            for (position, key) in keys.iter().enumerate() {
                let Some(t) = d.state.task(key).cloned() else { continue };
                let Some(id) = t.task_id else { continue };
                let mut description = t.description.clone().unwrap_or_default();
                if !t.scope.is_empty() && t.work.changes_files() {
                    description.push_str(&format!("\n\nScope: {}", t.scope.join(", ")));
                }
                let proposal = ProposalRecord {
                    id: new_id(),
                    project_id: root.project_id,
                    task_id: parent_id,
                    message_id: m.id,
                    position: position as u32,
                    proposal: json!({ "title": t.title, "description": description, "kind": t.work.task_kind(),
                        "acceptance_criteria": t.acceptance, "depends_on": [] , "organization_key": t.key, "owner": t.owner }),
                    status: ProposalStatus::Pending,
                    decided_by: None,
                    decision_note: None,
                    created_task_id: None,
                    created_at_ms: now,
                    decided_at_ms: None,
                };
                store::insert_proposal(tx, &proposal)?;
                let record = TaskRecord {
                    id,
                    project_id: root.project_id,
                    parent_task_id: Some(parent_id),
                    title: t.title.clone(),
                    description: (!description.trim().is_empty()).then(|| description.trim().to_owned()),
                    kind: t.work.task_kind(),
                    priority: root.priority,
                    acceptance_criteria: t.acceptance.clone(),
                    status: TaskStatus::Draft,
                    status_reason: None,
                    result: None,
                    failure: None,
                    origin: "proposal".into(),
                    origin_proposal_id: Some(proposal.id),
                    revision: 1,
                    created_at_ms: now,
                    updated_at_ms: now,
                    completed_at_ms: None,
                };
                check!(insert_task_in_tx(tx, &record, drafts)?);
                for dep in &t.depends_on {
                    if let Some(dep_id) = d.state.task(dep).and_then(|x| x.task_id) {
                        check!(add_dependency_in_tx(tx, &record, dep_id, now, drafts)?);
                    }
                }
                store::decide_proposal(
                    tx,
                    proposal.id,
                    ProposalStatus::Approved,
                    &by(&author),
                    Some("decided by Switchyard within the organization's limits"),
                    Some(id),
                    now,
                )?;
                drafts.push(draft(
                    DomainEvent::TaskProposalDecided {
                        proposal_id: proposal.id,
                        decision: "approved".into(),
                        created_task_id: Some(id),
                    },
                    &task_context(&parent),
                )?);
                check!(set_status(
                    tx,
                    id,
                    TaskStatus::Ready,
                    Some("delegated in the organization".into()),
                    None,
                    None,
                    now,
                    drafts
                )?);
                check!(refresh_readiness(tx, &record, now, drafts)?);
                drafts.push(draft(
                    DomainEvent::OrganizationTaskDelegated {
                        key: t.key.clone(),
                        subtask_id: id,
                        title: t.title.clone(),
                        work: t.work.as_str().into(),
                        owner: t.owner.clone(),
                        parent: t.parent.clone(),
                        delegated_by: author.clone(),
                    },
                    &ctx,
                )?);
            }
        }
    }
    // Accepted / cancelled tasks.
    for (key, accepted) in &d.closed_tasks {
        let Some(t) = d.state.task(key).cloned() else { continue };
        let Some(id) = t.task_id else { continue };
        if id == task_id {
            continue; // The objective is completed by delivery.
        }
        let current = store::get_task(tx, id)?;
        if current.status.is_terminal() {
            continue;
        }
        if *accepted {
            if current.status == TaskStatus::InProgress {
                check!(set_status(
                    tx,
                    id,
                    TaskStatus::AwaitingReview,
                    Some("reported to its supervisor".into()),
                    None,
                    None,
                    now,
                    drafts
                )?);
            }
            let result = json!({ "summary": t.summary, "accepted_by": by(&author) });
            check!(set_status(
                tx,
                id,
                TaskStatus::Completed,
                Some(format!("accepted by {}", by(&author))),
                Some(&result),
                None,
                now,
                drafts
            )?);
        } else {
            check!(set_status(
                tx,
                id,
                TaskStatus::Cancelled,
                Some(format!("cancelled by {}", by(&author))),
                None,
                None,
                now,
                drafts
            )?);
        }
    }
    // Journal the other changes.
    for c in &d.changes {
        let event = match c {
            Change::Assessed { task, verdict, by, text } => DomainEvent::OrganizationAssessed {
                key: task.clone(),
                verdict: verdict.as_str().into(),
                by: by.clone(),
                instructions: text.clone(),
            },
            Change::Observed { task, text } => DomainEvent::OrganizationObserved {
                key: task.clone(),
                text: text.clone(),
                interrupted: matches!(d.action, Action::Interrupt { .. }),
            },
            Change::Escalated { by, to, question } => DomainEvent::OrganizationEscalated {
                by: by.clone(),
                to: match to {
                    org::EscalateTo::User => "user".into(),
                    org::EscalateTo::Supervisor => "supervisor".into(),
                },
                question: question.clone(),
            },
            Change::DirectiveRejected { by, error } => {
                DomainEvent::OrganizationDirectiveRejected { by: by.clone(), error: error.clone() }
            }
            Change::GoalChecked { verdict, summary } => DomainEvent::OrganizationGoalChecked {
                verdict: verdict.as_str().into(),
                summary: summary.clone(),
            },
            Change::ScopeProposed { key } => DomainEvent::OrganizationScopeProposed {
                key: key.clone(),
                title: d.state.task(key).map(|t| t.title.clone()).unwrap_or_default(),
            },
            Change::Waiting { reason } => DomainEvent::OrganizationStatusChanged {
                status: "waiting".into(),
                reason: Some(reason.clone()),
            },
            Change::Paused => DomainEvent::OrganizationStatusChanged {
                status: "paused".into(),
                reason: d.state.reason.clone(),
            },
            Change::Resumed => {
                DomainEvent::OrganizationStatusChanged { status: "running".into(), reason: None }
            }
            Change::Intervention { id } => {
                let Some(i) = d.state.interventions.iter().find(|i| i.id == *id) else { continue };
                DomainEvent::OrganizationIntervention {
                    id: i.id,
                    kind: i.kind.as_str().into(),
                    key: i.task.clone(),
                    status: i.status.as_str().into(),
                    requested_by: match &i.requested_by {
                        org::intervene::Requester::User => "user".into(),
                        org::intervene::Requester::Core { .. } => "core".into(),
                        org::intervene::Requester::Supervisor { agent } => format!("agent:{agent}"),
                    },
                    reason: i.reason.clone(),
                    decided_by: i.decided_by.clone(),
                    outcome: i.outcome.clone(),
                }
            }
            Change::Done { summary } => DomainEvent::OrganizationStatusChanged {
                status: "done".into(),
                reason: Some(summary.clone()),
            },
            Change::Cancelled { reason } => DomainEvent::OrganizationStatusChanged {
                status: "cancelled".into(),
                reason: Some(reason.clone()),
            },
            Change::BudgetChanged { before, after, revision } => DomainEvent::OrganizationBudgetChanged {
                before: serde_json::to_value(before).map_err(corrupt)?,
                after: serde_json::to_value(after).map_err(corrupt)?,
                revision: *revision,
                by: "user".into(),
            },
            Change::BudgetWarning { text } => DomainEvent::OrganizationBudgetWarning { text: text.clone() },
            Change::Created | Change::AgentAdded { .. } | Change::TaskDelegated { .. } => continue,
        };
        drafts.push(draft(event, &ctx)?);
    }
    // Shared context.
    if !d.context.is_empty() {
        let mut first = None;
        let mut last = 0;
        for n in &d.context {
            let seq = org_store::append_context(
                tx,
                task_id,
                n.kind.as_str(),
                n.status.as_str(),
                &n.text,
                n.task.as_deref(),
                &n.source,
                n.supersedes,
                now,
            )?;
            first.get_or_insert(seq);
            last = seq;
        }
        drafts.push(draft(
            DomainEvent::OrganizationContextAdded { from_seq: first.unwrap_or(last), to_seq: last },
            &ctx,
        )?);
    }
    // The next action.
    let mut assignment = None;
    match d.action.clone() {
        Action::Supervise { checkpoint } => {
            if let Some(id) = d.state.task(&checkpoint.task).and_then(|t| t.task_id) {
                let t = store::get_task(tx, id)?;
                if t.status == TaskStatus::Ready {
                    check!(set_status(
                        tx,
                        id,
                        TaskStatus::InProgress,
                        Some("its supervisor coordinates it".into()),
                        None,
                        None,
                        now,
                        drafts
                    )?);
                }
            }
            drafts.push(draft(
                DomainEvent::OrganizationSupervisionStarted {
                    supervisor: checkpoint.supervisor.clone(),
                    key: checkpoint.task.clone(),
                    items: checkpoint.items.iter().map(item_label).collect(),
                },
                &ctx,
            )?);
        }
        Action::Work { task, agent, instructions } => {
            let t = d.state.task(&task).cloned();
            let a = d.state.agent(&agent).cloned();
            let (Some(t), Some(a)) = (t, a) else {
                return Ok(Err(invalid_state(format!("work {task} has no owner"))));
            };
            let role = t.work.role().unwrap_or(Role::Implement);
            let id = t.task_id.unwrap_or(task_id);
            let n = store::assignments_for_task(tx, id)?.len() + 1;
            let new = NewAssignment {
                task_id: id,
                role,
                provider: a.provider.clone(),
                model: a.model.clone(),
                workspace_id: rec.workspace_id,
                workspace_project: rec.project_id,
                origin: "workflow",
                step_key: Some(format!("org:{}#{n}", t.key)),
                by: by(&author),
                workspace_review: role == Role::Review,
            };
            tx.execute_batch("SAVEPOINT org_work")?;
            let mark = drafts.len();
            match create_assignment(tx, &new, now, drafts)? {
                Ok(aid) => {
                    tx.execute_batch("RELEASE org_work")?;
                    assignment = Some(aid);
                    drafts.push(draft(
                        DomainEvent::OrganizationWorkStarted {
                            key: t.key.clone(),
                            agent: a.key.clone(),
                            instructions,
                            assignment_id: Some(aid),
                        },
                        &ctx,
                    )?);
                }
                Err(e) => {
                    tx.execute_batch("ROLLBACK TO org_work; RELEASE org_work")?;
                    drafts.truncate(mark);
                    let reason =
                        format!("{} could not be started: {}. Resume to try again.", t.title, e.message);
                    if let Some(tt) = d.state.tasks.iter_mut().find(|x| x.key == t.key) {
                        tt.state = TaskState::Ready;
                        // The turn never started: its instructions go back, so the
                        // retry gets them (they were moved out for this turn).
                        let mut back = std::mem::take(&mut tt.current_instructions);
                        back.append(&mut tt.instructions);
                        tt.instructions = back;
                    }
                    d.state.activity = Activity::Idle;
                    d.state.status = OrgStatus::Waiting;
                    d.state.reason = Some(reason.clone());
                    d.action = Action::None;
                    drafts.push(draft(
                        DomainEvent::OrganizationStatusChanged {
                            status: "waiting".into(),
                            reason: Some(reason),
                        },
                        &ctx,
                    )?);
                }
            }
        }
        Action::Deliver { summary } => {
            if root.status == TaskStatus::InProgress {
                check!(set_status(
                    tx,
                    task_id,
                    TaskStatus::AwaitingReview,
                    Some("the organization finished; ready for delivery".into()),
                    None,
                    None,
                    now,
                    drafts
                )?);
            }
            let w = wf_store::get_workflow(tx, task_id)?;
            let reason = format!("The organization finished: {summary} Preparing its integration.");
            let wstate = WorkflowState {
                status: WorkflowStatus::Running,
                stage: Some(Stage::Delivery),
                delivery: Some("preparing".into()),
                reason: Some(reason.clone()),
                ..Default::default()
            };
            let value = serde_json::to_value(&wstate).map_err(corrupt)?;
            wf_store::update_workflow(
                tx,
                task_id,
                w.revision,
                &wf_store::WorkflowUpdate {
                    status: "running",
                    stage: Some(Stage::Delivery.as_str()),
                    step_key: None,
                    reason: Some(&reason),
                    state: &value,
                    workspace_id: None,
                    ended: false,
                },
                now,
            )?;
            drafts.push(draft(
                DomainEvent::WorkflowDeliveryChanged {
                    phase: "preparing".into(),
                    reason,
                    integration_id: w.integration_id,
                },
                &ctx,
            )?);
        }
        Action::Interrupt { .. } | Action::Stop | Action::None => {}
    }
    // Mirror the organization's status on its workflow (until delivery takes over).
    let wf_status = match d.state.status {
        OrgStatus::Running => Some("running"),
        OrgStatus::Waiting => Some("waiting"),
        OrgStatus::Paused => Some("paused"),
        OrgStatus::Cancelled => Some("cancelled"),
        OrgStatus::Done => None,
    };
    if let Some(s) = wf_status
        && d.state.status != state.status
    {
        let w = wf_store::get_workflow(tx, task_id)?;
        let mut wstate: WorkflowState = serde_json::from_value(w.state.clone()).map_err(corrupt)?;
        wstate.status = WorkflowStatus::parse(s).unwrap_or(WorkflowStatus::Running);
        wstate.reason = d.state.reason.clone();
        let value = serde_json::to_value(&wstate).map_err(corrupt)?;
        wf_store::update_workflow(
            tx,
            task_id,
            w.revision,
            &wf_store::WorkflowUpdate {
                status: s,
                stage: None,
                step_key: None,
                reason: d.state.reason.as_deref(),
                state: &value,
                workspace_id: None,
                ended: s == "cancelled",
            },
            now,
        )?;
        let event = match s {
            "waiting" => DomainEvent::WorkflowWaiting {
                step_key: None,
                reason: d.state.reason.clone().unwrap_or_default(),
            },
            "paused" => DomainEvent::WorkflowPaused { by: "desktop".into() },
            "running" => DomainEvent::WorkflowResumed { by: "desktop".into() },
            _ => DomainEvent::WorkflowCancelled { reason: d.state.reason.clone().unwrap_or_default() },
        };
        drafts.push(draft(event, &ctx)?);
    }
    let value = serde_json::to_value(&d.state).map_err(corrupt)?;
    org_store::update(
        tx,
        task_id,
        rec.revision,
        d.state.status.as_str(),
        d.state.reason.as_deref(),
        &value,
        matches!(d.state.status, OrgStatus::Done | OrgStatus::Cancelled),
        now,
    )?;
    let paused = Some(d.state.status == OrgStatus::Paused);
    Ok(Ok(Some(Followup { action: d.action, assignment, stop_session: None, paused })))
}

/// Follows the journal for every organization; started after the workflow driver.
pub(crate) fn spawn_org_driver(
    svc: TaskService,
    mut shutdown: watch::Receiver<Option<String>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let start = svc
            .storage
            .call(|c| {
                let lowest = org_store::active(c)?.iter().map(|o| o.last_event_seq).min();
                Ok(match lowest {
                    Some(seq) => seq,
                    None => switchyard_storage::events::last_seq(c)?.unwrap_or(0),
                })
            })
            .await;
        let start = match start {
            Ok(s) => s,
            Err(err) => {
                tracing::error!(
                    ?err,
                    "organization driver cannot read its starting point; organizations will not advance"
                );
                return;
            }
        };
        svc.recover_orgs().await;
        let monitor = Monitor::default();
        let filter = EventFilter { event_types: WATCHED.map(str::to_owned).to_vec(), ..Default::default() };
        let mut sub = svc.bus.subscribe(Some(start), filter);
        loop {
            tokio::select! {
                () = wait_shutdown(&mut shutdown) => break,
                next = sub.next() => match next {
                    Ok(event) => svc.react_org(&event, &monitor).await,
                    Err(RecvError::Closed) => break,
                    Err(err) => {
                        tracing::error!(?err, "organization driver cannot read the journal; retrying");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                },
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_paths_are_relative_to_the_workspace() {
        let ws = "/data/ws/1";
        assert_eq!(
            changed_paths("Write", &json!({"file_path": "/data/ws/1/src/a.rs"}), ws),
            vec!["src/a.rs"]
        );
        assert_eq!(changed_paths("Edit", &json!({"file_path": "/etc/passwd"}), ws), vec!["/etc/passwd"]);
        assert_eq!(
            changed_paths(
                "apply_patch",
                &json!({"changes": [{"path": "/data/ws/1/README.md"}, {"path": "/data/ws/1/src/x"}]}),
                ws
            ),
            vec!["README.md", "src/x"]
        );
        assert!(changed_paths("Read", &json!({"file_path": "/data/ws/1/a"}), ws).is_empty());
        assert!(!org::in_scope("/etc/passwd", &["src".to_owned()]));
    }

    #[test]
    fn the_objective_file_ignores_itself_and_never_writes_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        assert!(write_objective_sync(&ws, "v1").unwrap());
        assert_eq!(
            std::fs::read_to_string(ws.join(".switchyard/.gitignore")).unwrap(),
            org::BRIEFING_GITIGNORE
        );
        // An agent's edit is not kept, and a link planted at the name is
        // replaced, not followed.
        let outside = dir.path().join("outside.txt");
        std::fs::write(&outside, "keep").unwrap();
        std::fs::remove_file(ws.join(".switchyard/objective.md")).unwrap();
        std::os::unix::fs::symlink(&outside, ws.join(".switchyard/objective.md")).unwrap();
        assert!(write_objective_sync(&ws, "v2").unwrap());
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(ws.join(".switchyard/objective.md")).unwrap(), "v2");
        // A project's own .switchyard folder, or a link in its place, is left alone.
        let own = dir.path().join("own");
        std::fs::create_dir_all(own.join(".switchyard")).unwrap();
        std::fs::write(own.join(".switchyard/config"), "x").unwrap();
        assert!(!write_objective_sync(&own, "v1").unwrap());
        assert!(!own.join(".switchyard/objective.md").exists());
        let linked = dir.path().join("linked");
        std::fs::create_dir(&linked).unwrap();
        std::os::unix::fs::symlink(dir.path(), linked.join(".switchyard")).unwrap();
        assert!(!write_objective_sync(&linked, "v1").unwrap());
    }

    #[test]
    fn project_instruction_files_are_found_but_not_through_links() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        std::fs::write(ws.join("CLAUDE.md"), "x").unwrap();
        std::fs::create_dir(ws.join(".claude")).unwrap();
        std::fs::write(ws.join(".claude/CLAUDE.md"), "x").unwrap();
        std::os::unix::fs::symlink(ws.join("CLAUDE.md"), ws.join("AGENTS.md")).unwrap();
        std::fs::create_dir(ws.join("GEMINI.md")).unwrap();
        let found = super::super::assign::project_instructions(ws.to_str().unwrap());
        assert_eq!(found, ["CLAUDE.md", ".claude/CLAUDE.md"]);
    }
}
