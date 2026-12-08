//! Assignments: giving one role on a task to an agent, starting its session
//! with the task context, cancelling it, and operator notes.

use std::path::PathBuf;

use serde_json::json;
use switchyard_agents::{AgentProvider, SessionAccess};
use switchyard_events::{DomainEvent, EventDraft, new_id, now_ms};
use switchyard_protocol::methods::{TaskAssignmentResult, TasksAssignParams, TasksNoteResult};
use switchyard_protocol::{ErrorCode, ProtocolError};
use switchyard_storage::tasks::{self as store, AssignmentRecord, TaskRecord};
use switchyard_storage::{Connection, StorageError, events, projects, sessions};
use switchyard_tasks::{
    AssignmentStatus, CONTEXT_VERSION, ContextFinding, MessageKind, Role, TaskContext, TaskStatus,
};
use uuid::Uuid;

use super::{
    Checked, TaskService, check, convert, invalid_params, invalid_state, lookup, new_message, record_message,
    set_status, task_context,
};
use crate::handlers::errors;
use crate::journal::{commit_checked, draft};

/// Where a task goes back to when an assignment ends without a report: a
/// review returns to `awaiting_review`; other work to `awaiting_review` if
/// earlier work was reported, else to `ready`.
fn return_status(tx: &Connection, task: &TaskRecord, role: Role) -> Result<TaskStatus, StorageError> {
    if role == Role::Review {
        return Ok(TaskStatus::AwaitingReview);
    }
    let reported = store::assignments_for_task(tx, task.id)?
        .iter()
        .any(|a| a.status == AssignmentStatus::Reported && a.role != Role::Review);
    Ok(if reported { TaskStatus::AwaitingReview } else { TaskStatus::Ready })
}

/// Ends an open assignment (`reported`, `failed` or `cancelled`) and journals it.
pub(super) fn end_assignment(
    tx: &Connection,
    task: &TaskRecord,
    a: &AssignmentRecord,
    to: AssignmentStatus,
    outcome: &str,
    now: i64,
    drafts: &mut Vec<EventDraft>,
) -> Result<AssignmentRecord, StorageError> {
    let ended = store::set_assignment_status(
        tx,
        a.id,
        &[AssignmentStatus::Pending, AssignmentStatus::Active],
        to,
        Some(outcome),
        now,
    )?;
    drafts.push(draft(
        DomainEvent::TaskAssignmentEnded {
            assignment_id: a.id,
            status: to.as_str().into(),
            outcome: Some(super::bounded(outcome, 500)),
        },
        &EventContext { workspace_id: Some(a.workspace_id), ..task_context(task) },
    )?);
    Ok(ended)
}

use switchyard_events::EventContext;

/// Ends an assignment that did not report and moves its task back.
pub(super) fn abandon_assignment(
    tx: &Connection,
    assignment_id: Uuid,
    to: AssignmentStatus,
    outcome: &str,
    fail_task: bool,
    now: i64,
    drafts: &mut Vec<EventDraft>,
) -> Checked<AssignmentRecord> {
    let a = store::get_assignment(tx, assignment_id)?;
    if !a.status.is_open() {
        return Ok(Err(invalid_state(format!("the assignment is already {}", a.status))));
    }
    let t = store::get_task(tx, a.task_id)?;
    let ended = end_assignment(tx, &t, &a, to, outcome, now, drafts)?;
    let next = match t.status {
        TaskStatus::InProgress if fail_task => TaskStatus::Failed,
        TaskStatus::Assigned | TaskStatus::InProgress | TaskStatus::InReview => {
            return_status(tx, &t, a.role)?
        }
        _ => return Ok(Ok(ended)),
    };
    let failure = (next == TaskStatus::Failed).then_some(outcome);
    check!(set_status(tx, t.id, next, Some(super::bounded(outcome, 500)), None, failure, now, drafts)?);
    Ok(Ok(ended))
}

/// What a new assignment is (an operator's or a workflow step's).
pub(super) struct NewAssignment {
    pub task_id: Uuid,
    pub role: Role,
    pub provider: String,
    pub model: Option<String>,
    pub workspace_id: Uuid,
    pub workspace_project: Uuid,
    /// `operator` or `workflow`.
    pub origin: &'static str,
    pub step_key: Option<String>,
    pub by: String,
    /// Review work in an agent organization (ADR 0035): it reviews the shared
    /// workspace, not earlier work on its own task, so it starts from `ready`.
    pub workspace_review: bool,
}

/// The capabilities every workflow role needs from a provider. All roles
/// need tool permission requests routed to Switchyard: that is how policies
/// apply and how review sessions are kept read-only (ADR 0027).
pub(super) fn role_capabilities(role: Role, caps: &switchyard_agents::Capabilities) -> Result<(), String> {
    if !caps.permission_requests.is_supported() {
        return Err(format!(
            "it does not route permission requests to Switchyard, so it cannot {} on a task",
            role.as_str()
        ));
    }
    Ok(())
}

/// Creates a pending assignment and moves the task to `assigned`, in `tx`.
/// A workflow step that already has an assignment is refused (`step_key` is unique).
pub(super) fn create_assignment(
    tx: &Connection,
    n: &NewAssignment,
    now: i64,
    drafts: &mut Vec<EventDraft>,
) -> Checked<Uuid> {
    let t = check!(lookup(store::get_task(tx, n.task_id), ErrorCode::NotFound)?);
    if n.workspace_project != t.project_id {
        return Ok(Err(invalid_params("the workspace belongs to another project")));
    }
    let allowed = match n.role {
        Role::Review if n.workspace_review => {
            matches!(t.status, TaskStatus::Ready | TaskStatus::AwaitingReview)
        }
        Role::Review => t.status == TaskStatus::AwaitingReview,
        Role::Investigate | Role::Implement => {
            matches!(t.status, TaskStatus::Ready | TaskStatus::AwaitingReview)
        }
    };
    if !allowed {
        let need = if n.role == Role::Review { "awaiting_review" } else { "ready or awaiting_review" };
        return Ok(Err(invalid_state(format!(
            "a {} assignment needs a task that is {need}; the task is {}",
            n.role, t.status
        ))));
    }
    let others = store::open_assignments_on_workspace(tx, n.workspace_id, n.task_id)?;
    if let Some((other, other_role)) = others.first() {
        return Ok(Err(ProtocolError::new(
            ErrorCode::Conflict,
            format!(
                "workspace is in use by a {other_role} assignment of task {other}; one task works in a workspace at a \
                 time"
            ),
        )
        .with_data(json!({ "task_id": other }))));
    }
    let id = new_id();
    let record = AssignmentRecord {
        id,
        task_id: n.task_id,
        project_id: t.project_id,
        role: n.role,
        provider: n.provider.clone(),
        workspace_id: n.workspace_id,
        session_id: None,
        status: AssignmentStatus::Pending,
        context: None,
        context_version: None,
        review_fingerprint: None,
        last_event_seq: 0,
        outcome: None,
        created_at_ms: now,
        started_at_ms: None,
        ended_at_ms: None,
        origin: n.origin.into(),
        step_key: n.step_key.clone(),
        model: n.model.clone(),
    };
    match store::insert_assignment(tx, &record) {
        Ok(()) => {}
        Err(StorageError::Conflict(m)) => return Ok(Err(ProtocolError::new(ErrorCode::Conflict, m))),
        Err(e) => return Err(e),
    }
    drafts.push(draft(
        DomainEvent::TaskAssigned {
            assignment_id: id,
            role: n.role.as_str().into(),
            provider: n.provider.clone(),
            workspace_id: n.workspace_id,
            model: n.model.clone(),
            step_key: n.step_key.clone(),
        },
        &EventContext { workspace_id: Some(n.workspace_id), ..task_context(&t) },
    )?);
    let m = new_message(
        &t,
        Some(id),
        MessageKind::TaskAssignment,
        if n.origin == "workflow" { "core" } else { "operator" },
        None,
        "agent",
        json!({ "role": n.role, "provider": n.provider, "model": n.model, "workspace_id": n.workspace_id,
                "by": n.by, "step_key": n.step_key }),
        None,
        "recorded",
        now,
    );
    let summary = match &n.model {
        Some(model) => format!("{} assigned to {} ({model})", n.role, n.provider),
        None => format!("{} assigned to {}", n.role, n.provider),
    };
    record_message(tx, &t, &m, Some(&summary), drafts)?;
    check!(set_status(tx, n.task_id, TaskStatus::Assigned, Some(summary), None, None, now, drafts)?);
    Ok(Ok(id))
}

fn access_for(role: Role) -> SessionAccess {
    if role == Role::Review { SessionAccess::Review } else { SessionAccess::Write }
}

fn parse_provider(s: &str) -> Result<AgentProvider, ProtocolError> {
    s.parse::<AgentProvider>()
        .map_err(|_| invalid_params(format!("unknown provider {s:?}; expected \"claude_code\" or \"codex\"")))
}

/// A string fingerprint of every entry in the workspace (`lstat` scan).
pub(super) async fn workspace_fingerprint(path: &str) -> Result<String, ProtocolError> {
    let root = PathBuf::from(path);
    let summary = tokio::task::spawn_blocking(move || {
        crate::workspaces::fingerprint::scan(&root, crate::workspaces::fingerprint::MAX_ENTRIES)
    })
    .await
    .map_err(|e| errors::internal("workspace scan failed", e))?;
    Ok(format!("{:016x}/{}/{}", summary.fingerprint, summary.entries, summary.bytes))
}

impl TaskService {
    pub async fn assign(
        &self,
        p: TasksAssignParams,
        actor: String,
    ) -> Result<TaskAssignmentResult, ProtocolError> {
        let provider = parse_provider(&p.provider)?;
        self.check_provider(provider, p.role).await?;
        self.agents.validate_model(provider, p.model.as_deref()).await?;
        let workspace = self.workspaces.record(p.workspace_id).await?;
        let new = NewAssignment {
            task_id: p.task_id,
            role: p.role,
            provider: provider.as_str().into(),
            model: p.model,
            workspace_id: p.workspace_id,
            workspace_project: workspace.project_id,
            origin: "operator",
            step_key: None,
            by: actor,
            workspace_review: false,
        };
        let assignment_id = commit_checked(&self.storage, &self.bus, move |tx| {
            let mut drafts = Vec::new();
            // An operator assignment is a takeover: never while a workflow drives the task.
            if let Some(w) = switchyard_storage::workflows::find_workflow(tx, new.task_id)?
                && matches!(w.status.as_str(), "pending" | "running")
            {
                return Ok(Err(invalid_state(
                    "the task's workflow is running; pause or cancel it before assigning manually",
                )));
            }
            let id = check!(create_assignment(tx, &new, now_ms(), &mut drafts)?);
            Ok(Ok((id, drafts)))
        })
        .await?;
        if p.start {
            return self.start_assignment(assignment_id).await;
        }
        self.assignment_result(assignment_id).await
    }

    /// Refuses a provider that is not installed or cannot do `role` (its
    /// declared capabilities, ADR 0022/0033).
    pub(super) async fn check_provider(
        &self,
        provider: AgentProvider,
        role: Role,
    ) -> Result<(), ProtocolError> {
        let availability = self.agents.availability(provider, false).await;
        if let Some(error) = availability.error.clone().or_else(|| {
            (!availability.installed).then(|| format!("{} is not installed", availability.display_name))
        }) {
            return Err(ProtocolError::new(ErrorCode::AgentUnavailable, error));
        }
        role_capabilities(role, &switchyard_agents::capabilities(provider)).map_err(|m| {
            ProtocolError::new(ErrorCode::Unsupported, format!("{}: {m}", availability.display_name))
        })
    }

    async fn assignment_result(&self, id: Uuid) -> Result<TaskAssignmentResult, ProtocolError> {
        let (task, assignment) = self
            .storage
            .call(move |c| {
                let a = store::get_assignment(c, id)?;
                let t = store::get_task(c, a.task_id)?;
                Ok((convert::task(c, t)?, convert::assignment(c, a)?))
            })
            .await
            .map_err(errors::storage)?;
        Ok(TaskAssignmentResult { task, assignment })
    }

    /// Starts (or resumes) the assignment's session, records the context it
    /// was given, then sends the context as the first message.
    pub async fn start_assignment(&self, assignment_id: Uuid) -> Result<TaskAssignmentResult, ProtocolError> {
        if !self.starting.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(assignment_id) {
            return Err(ProtocolError::new(ErrorCode::Conflict, "the assignment is already being started"));
        }
        let result = self.start_assignment_once(assignment_id).await;
        self.starting.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&assignment_id);
        result
    }

    async fn start_assignment_once(
        &self,
        assignment_id: Uuid,
    ) -> Result<TaskAssignmentResult, ProtocolError> {
        /// The objective file, and the shared context file with the brief's index lines.
        type Briefing = (Option<String>, Option<(String, Vec<String>)>, Option<String>);
        type Prepared = (AssignmentRecord, TaskRecord, TaskContext, Vec<Uuid>, Option<Uuid>, Briefing);
        let (a, t, mut ctx, note_ids, reuse, (objective, shared, knowledge)): Prepared = self
            .storage
            .call(move |c| -> Result<Result<Prepared, ProtocolError>, StorageError> {
                let a = match store::get_assignment(c, assignment_id) {
                    Ok(a) => a,
                    Err(StorageError::NotFound(w)) => {
                        return Ok(Err(ProtocolError::new(ErrorCode::NotFound, format!("{w} not found"))));
                    }
                    Err(e) => return Err(e),
                };
                if a.status != AssignmentStatus::Pending {
                    return Ok(Err(invalid_state(format!("the assignment is {}, not pending", a.status))));
                }
                let t = store::get_task(c, a.task_id)?;
                if t.status != TaskStatus::Assigned {
                    return Ok(Err(invalid_state(format!("the task is {}, not assigned", t.status))));
                }
                let spec = ContextSpec {
                    assignment_id: a.id,
                    role: a.role,
                    step_key: a.step_key.clone(),
                    origin: a.origin.clone(),
                    workspace_id: a.workspace_id,
                };
                let (ctx, notes) = build_context(c, &t, &spec)?;
                // Continue the conversation of this task's previous session for
                // the same role, provider and workspace, when it can be resumed.
                // A team member starts fresh every turn instead (context v12): its
                // earlier turns come from Core's record (`previous_turns`), not a
                // conversation that grows with every turn.
                let reuse = store::assignments_for_task(c, t.id)?
                    .into_iter()
                    .rev()
                    .filter(|p| {
                        p.id != a.id
                            && !is_team_step(a.step_key.as_deref())
                            && p.role == a.role
                            && p.provider == a.provider
                            && p.model == a.model
                            && p.workspace_id == a.workspace_id
                    })
                    .find_map(|p| p.session_id)
                    .map(|s| sessions::get(c, s))
                    .transpose()?
                    .filter(|s| {
                        s.state.is_terminal()
                            && s.access == access_for(a.role)
                            && switchyard_agents::capabilities(s.provider).resume_session.is_supported()
                    })
                    .map(|s| s.id);
                // ADR 0063: a session whose last turn already read a large context
                // is not resumed: the next turn would start with that history and
                // soon pay for its compaction. A fresh session gets Core's record
                // of the earlier turns instead, as a team member does.
                let (reuse, ctx) = match reuse {
                    Some(s) if last_context_tokens(c, s)?.is_some_and(|n| n >= ROTATE_CONTEXT_TOKENS) => {
                        tracing::info!(session = %s, task = %t.id, "starting a fresh session: the last one's context is large");
                        let mut ctx = ctx;
                        ctx.previous_turns = earlier_turns(c, &t, &spec, &ctx.workspace_path, true)?;
                        (None, ctx)
                    }
                    other => (other, ctx),
                };
                let (objective, shared, knowledge) = match ctx.organization {
                    Some(_) => (
                        super::organization::objective_for(c, &t)?,
                        super::organization::context_for(c, &t)?,
                        super::organization::knowledge_for(c, t.project_id)?.map(|(text, _)| text),
                    ),
                    None => (None, None, None),
                };
                Ok(Ok((a, t, ctx, notes.iter().map(|m| m.id).collect(), reuse, (objective, shared, knowledge))))
            })
            .await
            .map_err(errors::storage)??;

        // The objective in full, in the workspace, for the brief to point to.
        if let (Some(content), Some(brief)) = (objective, ctx.organization.as_mut())
            && super::organization::write_objective(&ctx.workspace_path, content).await
        {
            brief.objective_file = Some(switchyard_tasks::organization::OBJECTIVE_FILE.to_owned());
        }
        // ADR 0063: the shared context in full; the brief keeps index lines for long entries.
        if let (Some((content, index)), Some(brief)) = (shared, ctx.organization.as_mut()) {
            let content = switchyard_events::redact::redact_str(&content).into_owned();
            let name = super::organization::context_file_name();
            if super::organization::write_briefing(&ctx.workspace_path, vec![(name, content)]).await {
                brief.context_file = Some(switchyard_tasks::organization::CONTEXT_FILE.to_owned());
                brief.shared_context = index;
            }
        }
        // ADR 0063: what earlier teams in the project decided and found.
        if let (Some(text), Some(brief)) = (knowledge, ctx.organization.as_mut()) {
            let name = super::organization::briefing_name(switchyard_tasks::organization::KNOWLEDGE_FILE);
            if super::organization::write_briefing(&ctx.workspace_path, vec![(name, text)]).await {
                brief.knowledge_file = Some(switchyard_tasks::organization::KNOWLEDGE_FILE.to_owned());
            }
        }
        let provider = parse_provider(&a.provider)?;
        let access = access_for(a.role);
        let context_json =
            serde_json::to_value(&ctx).map_err(|e| errors::internal("cannot encode the task context", e))?;
        let prompt = switchyard_tasks::render(&ctx);

        // Core may still be stopping the session of the assignment that just
        // reported here: wait for that stop only. Core never stops any other
        // session (for example one the operator resumed); then the start fails
        // with `workspace_occupied`.
        self.wait_for_reported_stops(a.workspace_id).await;
        // Taken after that stop, so only changes during this review count.
        let fingerprint = match a.role {
            Role::Review => Some(workspace_fingerprint(&ctx.workspace_path).await?),
            _ => None,
        };
        // The exact content under review, as a Git tree (ADR 0029): an
        // integration later requires the delivered tree to equal it.
        let review_tree = match a.role {
            Role::Review => {
                let w = self.workspaces.record(a.workspace_id).await?;
                Some(
                    self.workspaces
                        .content_tree(&w)
                        .await
                        .map_err(|e| errors::internal("cannot record the reviewed content", e))?,
                )
            }
            _ => None,
        };
        let started = match reuse {
            Some(session_id) => self.agents.resume(session_id, None).await.map(|s| (s, true)),
            None => self
                .agents
                // The assignment's model goes to the native adapter exactly
                // (`--model` for Claude, `model` on Codex's thread/start).
                .start(provider, access, a.workspace_id, Some(t.project_id), None, a.model.clone())
                .await
                .map(|s| (s, false)),
        };
        let (session, resumed) = match started {
            Ok(s) => s,
            Err(err) => {
                self.give_up(a.id, None, &format!("the session could not be started: {}", err.message)).await;
                return Err(err);
            }
        };
        let session_id = session.id;
        let team = match a.step_key.as_deref() {
            Some(k) if k.starts_with("org:") => {
                let task = a.task_id;
                self.storage
                    .call(move |c| switchyard_storage::organizations::for_task(c, task))
                    .await
                    .ok()
                    .flatten()
                    .map(|r| r.task_id)
            }
            _ => None,
        };
        let committed = commit_checked(&self.storage, &self.bus, move |tx| {
            let now = now_ms();
            let mut drafts = Vec::new();
            let after_seq = events::last_seq(tx)?.unwrap_or(0);
            let a = match store::start_assignment(
                tx,
                a.id,
                session_id,
                &context_json,
                CONTEXT_VERSION,
                fingerprint.as_deref(),
                after_seq,
                now,
            ) {
                Ok(a) => a,
                Err(StorageError::Conflict(m)) => return Ok(Err(ProtocolError::new(ErrorCode::Conflict, m))),
                Err(e) => return Err(e),
            };
            store::mark_delivered(tx, &note_ids, a.id, now)?;
            if let Some(tree) = &review_tree {
                switchyard_storage::integrations::set_review_tree(tx, a.id, tree)?;
            }
            drafts.push(draft(
                DomainEvent::TaskAssignmentStarted {
                    assignment_id: a.id,
                    session_id,
                    access: access.as_str().into(),
                    context_version: CONTEXT_VERSION,
                    resumed,
                },
                &EventContext { workspace_id: Some(a.workspace_id), ..task_context(&t) },
            )?);
            let to = if a.role == Role::Review { TaskStatus::InReview } else { TaskStatus::InProgress };
            check!(set_status(
                tx,
                t.id,
                to,
                Some(format!("{} session started", a.role)),
                None,
                None,
                now,
                &mut drafts
            )?);
            Ok(Ok(((), drafts)))
        })
        .await;
        if let Err(err) = committed {
            self.stop_session(session_id).await;
            // Ends the assignment only if it is still pending: if another
            // start won the race, its assignment and session are left alone.
            self.give_up(
                assignment_id,
                None,
                &format!("the assignment could not be recorded: {}", err.message),
            )
            .await;
            return Err(err);
        }
        // ADR 0058: a team's member session is registered with the team's gate
        // before its prompt goes out; a paused team gets no new turn.
        if let Some(team) = team
            && !self.gate.register(team, session_id)
        {
            let _ = self
                .cancel_assignment(assignment_id, Some(super::PAUSED_BY_USER.into()), "core".into())
                .await;
            self.stop_session(session_id).await;
            return Err(invalid_state("the team was paused"));
        }
        if let Err(err) = self.agents.send(session_id, prompt, false).await {
            self.give_up(
                assignment_id,
                Some(session_id),
                &format!("the task context was not delivered: {}", err.message),
            )
            .await;
            self.stop_session(session_id).await;
            return Err(err);
        }
        self.assignment_result(assignment_id).await
    }

    /// Ends an open assignment without a report (logging, never failing the caller).
    /// Ends an assignment this start call owns: still pending without a
    /// session (`owned_session` None), or active with exactly `owned_session`.
    /// Anything else belongs to a concurrent start and is left alone.
    pub(super) async fn give_up(&self, assignment_id: Uuid, owned_session: Option<Uuid>, outcome: &str) {
        let outcome = outcome.to_owned();
        let r = commit_checked(&self.storage, &self.bus, move |tx| {
            let mut drafts = Vec::new();
            let current = store::get_assignment(tx, assignment_id)?;
            let owned = match owned_session {
                None => current.status == AssignmentStatus::Pending && current.session_id.is_none(),
                Some(s) => current.status == AssignmentStatus::Active && current.session_id == Some(s),
            };
            if !owned {
                return Ok(Ok(((), drafts)));
            }
            check!(abandon_assignment(
                tx,
                assignment_id,
                AssignmentStatus::Failed,
                &outcome,
                false,
                now_ms(),
                &mut drafts
            )?);
            Ok(Ok(((), drafts)))
        })
        .await;
        if let Err(err) = r {
            tracing::warn!(%assignment_id, ?err, "cannot end the assignment");
        }
    }

    /// The operator cancels an open assignment; its session is stopped.
    pub async fn cancel_assignment(
        &self,
        assignment_id: Uuid,
        reason: Option<String>,
        actor: String,
    ) -> Result<TaskAssignmentResult, ProtocolError> {
        let outcome =
            reason.filter(|r| !r.trim().is_empty()).unwrap_or_else(|| format!("cancelled by {actor}"));
        let stop = commit_checked(&self.storage, &self.bus, move |tx| {
            let mut drafts = Vec::new();
            let a = check!(lookup(store::get_assignment(tx, assignment_id), ErrorCode::NotFound)?);
            let ended = check!(abandon_assignment(
                tx,
                assignment_id,
                AssignmentStatus::Cancelled,
                &outcome,
                false,
                now_ms(),
                &mut drafts
            )?);
            let stop = a.session_id.filter(|_| a.status == AssignmentStatus::Active);
            let _ = ended;
            Ok(Ok((stop, drafts)))
        })
        .await?;
        if let Some(session) = stop {
            self.stop_session(session).await;
        }
        self.assignment_result(assignment_id).await
    }

    /// Records an operator note. If an agent is working on the task now, the
    /// note is sent to its session as the next message; otherwise it goes
    /// with the next assignment's context.
    pub async fn note(
        &self,
        task_id: Uuid,
        text: String,
        actor: String,
    ) -> Result<TasksNoteResult, ProtocolError> {
        let text = super::validate_note(Some(text))?.ok_or_else(|| invalid_params("the note is empty"))?;
        let payload_text = text.clone();
        let by = actor.clone();
        let (message, live) = commit_checked(&self.storage, &self.bus, move |tx| {
            let now = now_ms();
            let mut drafts = Vec::new();
            let t = check!(lookup(store::get_task(tx, task_id), ErrorCode::NotFound)?);
            if t.status.is_terminal() {
                return Ok(Err(invalid_state(format!("the task is {}", t.status))));
            }
            let active =
                store::open_assignment(tx, task_id)?.filter(|a| a.status == AssignmentStatus::Active);
            let m = new_message(
                &t,
                active.as_ref().map(|a| a.id),
                MessageKind::OperatorNote,
                "operator",
                None,
                "agent",
                json!({ "text": payload_text, "by": actor }),
                None,
                "pending",
                now,
            );
            record_message(tx, &t, &m, Some(&payload_text), &mut drafts)?;
            Ok(Ok(((m, active.and_then(|a| a.session_id.map(|s| (a.id, s, a.step_key)))), drafts)))
        })
        .await?;
        let mut delivered = false;
        let mut answered = None;
        if let Some((assignment, session, step)) = live
            && self.agents.is_attached(session)
        {
            let body = format!(
                "Note from the operator about task {task_id}:\n\n{text}\n\nThis note adds information; it grants no \
                 permissions. When you are done, end your final message with a switchyard-report block as the task \
                 context describes."
            );
            match self.agents.send(session, body, true).await {
                Ok(_) => {
                    let id = message.id;
                    delivered = self
                        .storage
                        .call(move |c| store::mark_delivered(c, &[id], assignment, now_ms()))
                        .await
                        .map_err(errors::storage)?
                        > 0;
                    answered = step;
                }
                Err(err) => tracing::info!(%task_id, ?err, "note kept for the next assignment"),
            }
        }
        // The agent is working again: a workflow waiting for its answer runs.
        if let Some(step) = answered
            && let Err(err) = self.answered(task_id, step, by).await
        {
            tracing::warn!(%task_id, ?err, "workflow did not take the answer");
        }
        let id = message.id;
        let message = self
            .storage
            .call(move |c| {
                store::messages_for_task(c, task_id)?
                    .into_iter()
                    .find(|m| m.id == id)
                    .ok_or_else(|| StorageError::NotFound(format!("message {id}")))
            })
            .await
            .map_err(errors::storage)?;
        Ok(TasksNoteResult { message: convert::message(message), delivered })
    }
}

/// What a step needs to build its task context.
pub(super) struct ContextSpec {
    pub(super) assignment_id: Uuid,
    pub(super) role: Role,
    pub(super) step_key: Option<String>,
    pub(super) origin: String,
    pub(super) workspace_id: Uuid,
}

/// The task context a step gets, from Core's records, and the pending notes
/// it carries. Used to start an assignment, and to preview the next step.
/// The project's instruction files present in the workspace (regular
/// files, not links), workspace-relative.
pub(crate) fn project_instructions(workspace: &str) -> Vec<String> {
    let root = std::path::Path::new(workspace);
    switchyard_tasks::PROJECT_INSTRUCTION_FILES
        .iter()
        .filter(|f| std::fs::symlink_metadata(root.join(f)).is_ok_and(|m| m.is_file()))
        .map(|f| (*f).to_owned())
        .collect()
}

pub(super) fn build_context(
    c: &switchyard_storage::Connection,
    t: &TaskRecord,
    spec: &ContextSpec,
) -> Result<(TaskContext, Vec<switchyard_storage::tasks::MessageRecord>), StorageError> {
    let ws = switchyard_storage::workspaces::get(c, spec.workspace_id)?;
    let project = projects::get(c, t.project_id)?;
    // ADR 0058 (A3): every dependency's hand-off, bounded together.
    let mut handoffs = Vec::new();
    // A team member's dependencies have report files in the shared workspace (ADR 0052).
    let team = switchyard_storage::organizations::for_task(c, t.id)?
        .and_then(|r| super::organization::state_of(&r).ok());
    for (id, _) in store::dependencies_of(c, t.id)? {
        let d = store::get_task(c, id)?;
        let handoff = dependency_handoff(c, d.id, &ws.path)?;
        let report_file = team
            .as_ref()
            .and_then(|s| s.task_by_id(d.id))
            .map(|k| switchyard_tasks::organization::digest::report_file(&k.key))
            .filter(|f| {
                std::fs::symlink_metadata(std::path::Path::new(&ws.path).join(f)).is_ok_and(|m| m.is_file())
            });
        let report = handoff.report.map(|mut r| {
            switchyard_events::redact::redact_json(&mut r);
            r
        });
        handoffs.push(switchyard_tasks::handoff::HandoffInput {
            task_id: d.id,
            title: d.title.clone(),
            status: d.status,
            result_summary: d.result.as_ref().and_then(|r| r["summary"].as_str()).map(str::to_owned),
            assignment_id: handoff.assignment_id,
            report,
            files_read: handoff.files_read,
            files_omitted: handoff.files_omitted,
            report_file,
        });
    }
    let bounded = switchyard_tasks::handoff::bound(&handoffs, switchyard_tasks::handoff::MAX_HANDOFF_BYTES);
    // Review triage (ADR 0038): the reasoning step sees the review's
    // findings; the next implementation or review sees its answer.
    let review_triage = spec.role == Role::Investigate
        && spec.step_key.as_deref().is_some_and(switchyard_tasks::workflow::is_triage_step);
    let reasoning =
        if matches!(spec.role, Role::Implement | Role::Review) { latest_reasoning(c, t.id)? } else { None };
    let review_findings = if spec.role == Role::Implement || review_triage {
        store::findings_for_task(c, t.id)?
            .into_iter()
            .filter(|f| f.status == "open")
            .map(|f| ContextFinding {
                severity: f.severity,
                title: f.title,
                path: f.path,
                line: f.line,
                explanation: f.explanation,
                suggestion: f.suggestion,
            })
            .collect()
    } else {
        Vec::new()
    };
    let notes = store::pending_notes(c, t.id)?;
    let investigation = if matches!(spec.role, Role::Implement | Role::Review) {
        investigation_of(c, t.id, &ws.path)?
    } else {
        None
    };
    let ws_path = ws.path.clone();
    let ctx = TaskContext {
        version: CONTEXT_VERSION,
        task_id: t.id,
        assignment_id: spec.assignment_id,
        role: spec.role,
        title: t.title.clone(),
        description: t.description.clone(),
        kind: t.kind,
        priority: t.priority,
        acceptance_criteria: t.acceptance_criteria.clone(),
        project_name: project.name,
        workspace_path: ws.path,
        workspace_branch: ws.branch,
        dependencies: bounded.dependencies,
        dependencies_omitted: bounded.omitted,
        review_findings,
        operator_notes: notes.iter().filter_map(|m| m.payload["text"].as_str().map(str::to_owned)).collect(),
        restrictions: TaskContext::standard_restrictions(spec.role),
        organization: super::organization::brief_for(c, t)?,
        project_instructions: project_instructions(&ws_path),
        review_triage,
        reasoning,
        subtask: subtask_of(c, t.id, spec.step_key.as_deref())?,
        investigation,
        previous_turns: previous_turns(c, t, spec, &ws_path)?,
        references: None,
        test_results: if matches!(spec.role, Role::Review | Role::Investigate | Role::Implement)
            && spec.origin == "workflow"
        {
            super::tests::latest_for_context(c, t.id)?
        } else {
            None
        },
    };
    let mut ctx = ctx;
    ctx.references = ctx.organization.as_ref().and_then(|o| references(&ws_path, &o.refs));
    Ok((ctx, notes))
}

/// The text of the code a supervisor named (`refs`, context v12), read from the
/// workspace now, redacted, at most [`switchyard_tasks::context::MAX_REFERENCES_BYTES`]
/// in all; a missing file or range is said, never skipped silently.
fn references(workspace: &str, refs: &[String]) -> Option<String> {
    use switchyard_tasks::context::MAX_REFERENCES_BYTES;
    use switchyard_tasks::organization::parse_ref;
    /// Lines of a whole file named without a range.
    const WHOLE_FILE_LINES: usize = 200;
    if refs.is_empty() {
        return None;
    }
    let mut out = String::new();
    for r in refs {
        let Some((path, range)) = parse_ref(r) else { continue };
        let Ok(text) = std::fs::read_to_string(std::path::Path::new(workspace).join(path)) else {
            out.push_str(&format!("### {r}\n(not found in the workspace)\n"));
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        let (from, to) = match range {
            Some((a, b)) => (a as usize, (b as usize).min(lines.len())),
            None => (1, lines.len().min(WHOLE_FILE_LINES)),
        };
        if from > lines.len() {
            out.push_str(&format!("### {r}\n(the file has only {} lines)\n", lines.len()));
            continue;
        }
        let mut block = format!("### {path}:{from}-{to}\n```\n");
        for (i, l) in lines[from - 1..to].iter().enumerate() {
            block.push_str(&format!("{:>5} {l}\n", from + i));
        }
        block.push_str("```\n");
        if range.is_none() && lines.len() > to {
            block.push_str(&format!("(the first {to} of {} lines)\n", lines.len()));
        }
        if out.len() + block.len() > MAX_REFERENCES_BYTES {
            out.push_str(&format!("### {r}\n(left out: the named code exceeds Switchyard's bound)\n"));
            continue;
        }
        out.push_str(&block);
    }
    (!out.is_empty()).then(|| switchyard_events::redact::redact_string(out))
}

/// Whether an assignment is a team member's turn (ADR 0035 step keys `org:…`).
fn is_team_step(step_key: Option<&str>) -> bool {
    step_key.is_some_and(|k| k.starts_with("org:"))
}

/// A team member's earlier turns on this task, rebuilt from Core's journal for
/// its fresh session (context v12): each earlier assignment's own calls (the
/// command ledger within that assignment's time) and messages, whatever its
/// outcome; the newest [`MAX_UNFINISHED`](switchyard_tasks::organization::recovery::MAX_UNFINISHED)
/// in detail, bounded together. `None` for other work and a first turn.
fn previous_turns(
    c: &Connection,
    t: &TaskRecord,
    spec: &ContextSpec,
    workspace: &str,
) -> Result<Option<String>, StorageError> {
    if !is_team_step(spec.step_key.as_deref()) {
        return Ok(None);
    }
    earlier_turns(c, t, spec, workspace, false)
}

/// A session whose last turn read at least this many tokens in one request is
/// not resumed (ADR 0063): half of the compaction window Core gives Claude
/// (`claude::AUTO_COMPACT_WINDOW`, ADR 0060), so the fresh session starts well
/// before a compaction would cost about the history's size again.
pub(super) const ROTATE_CONTEXT_TOKENS: u64 = 100_000;

/// The largest context one request of `session`'s last turn read, as the
/// provider reported it; `None` when it did not (then the session is resumed
/// as before: a missing figure is never taken as small or large).
fn last_context_tokens(c: &Connection, session: Uuid) -> Result<Option<u64>, StorageError> {
    use switchyard_events::EventFilter;
    let mut last = None;
    let mut after = 0;
    loop {
        let page = events::read(
            c,
            &EventFilter {
                after_seq: Some(after),
                session_id: Some(session),
                event_types: vec!["agent.turn_completed".into()],
                limit: 1000,
                ..Default::default()
            },
        )?;
        let full = page.len() == 1000;
        after = page.last().map_or(after, |e| e.seq);
        if let Some(e) = page.last() {
            last = Some(e.payload["requests"]["max_context_tokens"].as_u64());
        }
        if !full {
            break;
        }
    }
    Ok(last.flatten())
}

/// The record of the earlier turns of `spec`'s role on this task: of team
/// steps only, or (`any_step`, a rotated session) of every assignment.
fn earlier_turns(
    c: &Connection,
    t: &TaskRecord,
    spec: &ContextSpec,
    workspace: &str,
    any_step: bool,
) -> Result<Option<String>, StorageError> {
    use switchyard_events::EventFilter;
    use switchyard_events::redact::redact_string;
    use switchyard_tasks::organization::recovery::{self, Audience, UnfinishedTurn};
    let earlier: Vec<AssignmentRecord> = store::assignments_for_task(c, t.id)?
        .into_iter()
        .filter(|a| {
            a.id != spec.assignment_id
                && a.role == spec.role
                && (any_step || is_team_step(a.step_key.as_deref()))
                && a.session_id.is_some()
                && a.started_at_ms.is_some()
        })
        .collect();
    if earlier.is_empty() {
        return Ok(None);
    }
    let dropped = earlier.len().saturating_sub(recovery::MAX_UNFINISHED);
    let mut turns = Vec::new();
    for a in &earlier[dropped..] {
        let (Some(sid), Some(from)) = (a.session_id, a.started_at_ms) else { continue };
        let until = a.ended_at_ms.unwrap_or(i64::MAX);
        // A session may have served several turns (before v12): only this one's events.
        let mut all = Vec::new();
        let mut after = 0;
        loop {
            let page = events::read(
                c,
                &EventFilter {
                    after_seq: Some(after),
                    session_id: Some(sid),
                    event_types: vec![
                        "agent.tool_started".into(),
                        "agent.tool_completed".into(),
                        "agent.tool_failed".into(),
                        "agent.message".into(),
                    ],
                    limit: 1000,
                    ..Default::default()
                },
            )?;
            let full = page.len() == 1000;
            after = page.last().map_or(after, |e| e.seq);
            all.extend(page.into_iter().filter(|e| e.occurred_at_ms >= from && e.occurred_at_ms <= until));
            if !full {
                break;
            }
        }
        let (messages, tools): (Vec<_>, Vec<_>) =
            all.into_iter().partition(|e| e.event_type == "agent.message");
        let mut text = String::new();
        let mut text_cut = false;
        for e in &messages {
            if let Ok(DomainEvent::AgentMessage { text: t, truncated, .. }) = e.decode() {
                text_cut |= truncated;
                text.push_str(&t);
                text.push_str("\n\n");
            }
        }
        let no_exit_codes = a
            .provider
            .parse::<AgentProvider>()
            .is_ok_and(|p| switchyard_agents::command_fields_not_exposed(p).contains(&"exit_code"));
        // The outcome names the status already ("reported: implementation", "paused by the user").
        let why = a.outcome.clone().filter(|o| !o.trim().is_empty()).unwrap_or_else(|| a.status.to_string());
        turns.push(UnfinishedTurn {
            why,
            calls: super::organization::recovery_calls(
                crate::agents::commands::project(&tools, false, now_ms()),
                workspace,
            ),
            text: (!text.trim().is_empty()).then(|| redact_string(text)),
            text_cut,
            no_exit_codes,
        });
    }
    Ok(Some(recovery::render_for(&turns, dropped, Audience::Member)))
}

/// Most files listed from an investigation.
const MAX_FILES_READ: usize = 40;
/// Files a dependency's hand-off lists at most before the bound
/// (`switchyard_tasks::handoff`) chooses; more are counted (ADR 0058).
const MAX_HANDOFF_FILES: usize = 400;

/// The task's latest reported investigation (not a triage): its report from
/// Core's record, and the files its session opened during that step, from
/// the journal's tool calls (Claude's `file_path`/`path`, ACP `locations`).
fn investigation_of(
    c: &switchyard_storage::Connection,
    task: Uuid,
    workspace: &str,
) -> Result<Option<switchyard_tasks::context::ContextInvestigation>, StorageError> {
    let Some(a) = store::assignments_for_task(c, task)?.into_iter().rev().find(|a| {
        a.role == Role::Investigate
            && a.status == AssignmentStatus::Reported
            && !a.step_key.as_deref().is_some_and(switchyard_tasks::workflow::is_triage_step)
    }) else {
        return Ok(None);
    };
    let report = store::messages_for_task(c, task)?
        .into_iter()
        .rev()
        .find(|m| m.assignment_id == Some(a.id) && m.sender == "agent" && m.payload.get("report").is_some())
        .map(|m| m.payload["report"].clone());
    let Some(report) = report else { return Ok(None) };
    let summary = report["summary"].as_str().map(|s| super::bounded(s, 2000)).unwrap_or_default();
    let details = report["details"].as_str().map(|s| super::bounded(s, 6000));
    let (files, _) = files_read_by(c, &a, workspace, false, MAX_FILES_READ)?;
    Ok(Some(switchyard_tasks::context::ContextInvestigation { summary, details, files_read: files }))
}

/// The files an assignment's session opened, from the journal's tool calls
/// (Claude's `file_path`/`path`, ACP `locations`), workspace-relative, in the
/// order first opened. With `anchors`, a read of a line range is listed as
/// `path:FROM-TO` (Claude's Read `offset`/`limit`), each range once.
fn files_read_by(
    c: &switchyard_storage::Connection,
    a: &AssignmentRecord,
    workspace: &str,
    anchors: bool,
    cap: usize,
) -> Result<(Vec<String>, usize), StorageError> {
    let mut files: Vec<String> = Vec::new();
    let mut beyond: Vec<String> = Vec::new();
    let (Some(session), Some(from)) = (a.session_id, a.started_at_ms) else { return Ok((files, 0)) };
    let until = a.ended_at_ms.unwrap_or(i64::MAX);
    let base = format!("{}/", workspace.trim_end_matches('/'));
    for input in switchyard_storage::events::tool_inputs(c, session, from, until, 1000)? {
        let input = &input;
        let mut paths: Vec<&str> =
            ["file_path", "path", "notebook_path"].iter().filter_map(|k| input[*k].as_str()).collect();
        if let Some(locs) = input["locations"].as_array() {
            paths.extend(locs.iter().filter_map(|l| l["path"].as_str()));
        }
        let range = match (input["offset"].as_u64(), input["limit"].as_u64()) {
            (Some(o), Some(l)) if anchors && l > 0 => Some(format!(":{o}-{}", o + l - 1)),
            (Some(o), None) if anchors => Some(format!(":{o}-")),
            _ => None,
        };
        for p in paths {
            let rel = p.strip_prefix(&base).unwrap_or(p);
            // Only files inside the workspace, never `..` or absolute paths elsewhere.
            if rel.starts_with('/') || rel.split('/').any(|c| c == "..") || rel.is_empty() {
                continue;
            }
            let entry = format!("{rel}{}", range.as_deref().unwrap_or(""));
            if files.contains(&entry) || beyond.contains(&entry) {
                continue;
            }
            // Past the cap, entries are counted, never silently dropped.
            if files.len() < cap { files.push(entry) } else { beyond.push(entry) }
        }
    }
    Ok((files, beyond.len()))
}

/// What a dependency hands to the work after it (ADR 0058): its latest
/// reported assignment's structured report (Core's record of it, a claim)
/// and the files that assignment's session opened (Core's journal).
#[derive(Default)]
struct Handoff {
    assignment_id: Option<Uuid>,
    report: Option<serde_json::Value>,
    files_read: Vec<String>,
    /// Files opened past [`MAX_HANDOFF_FILES`]: counted in the hand-off.
    files_omitted: usize,
}

fn dependency_handoff(
    c: &switchyard_storage::Connection,
    task: Uuid,
    workspace: &str,
) -> Result<Handoff, StorageError> {
    let Some(a) = store::assignments_for_task(c, task)?.into_iter().rev().find(|a| {
        a.status == AssignmentStatus::Reported
            && !a.step_key.as_deref().is_some_and(switchyard_tasks::workflow::is_triage_step)
    }) else {
        return Ok(Handoff::default());
    };
    // Only an object is a structured report; anything else is not handed on.
    let report = store::messages_for_task(c, task)?
        .into_iter()
        .rev()
        .find(|m| m.assignment_id == Some(a.id) && m.sender == "agent")
        .map(|m| m.payload["report"].clone())
        .filter(serde_json::Value::is_object);
    let (files_read, files_omitted) = files_read_by(c, &a, workspace, true, MAX_HANDOFF_FILES)?;
    Ok(Handoff { assignment_id: Some(a.id), report, files_read, files_omitted })
}

/// Reasoning's latest triage report on the task, unless a review came after
/// it (ADR 0038). Read from Core's own record of the report.
fn latest_reasoning(
    c: &switchyard_storage::Connection,
    task: Uuid,
) -> Result<Option<switchyard_tasks::context::ContextReasoning>, StorageError> {
    for m in store::messages_for_task(c, task)?.into_iter().rev() {
        let report = &m.payload["report"];
        match report["type"].as_str() {
            Some("review") => return Ok(None),
            Some("triage") => {
                let Ok(decision) = serde_json::from_value(report["decision"].clone()) else {
                    return Ok(None);
                };
                return Ok(Some(switchyard_tasks::context::ContextReasoning {
                    decision,
                    summary: report["summary"].as_str().map(|s| super::bounded(s, 2000)).unwrap_or_default(),
                    details: report["details"].as_str().map(|s| super::bounded(s, 4000)),
                }));
            }
            _ => {}
        }
    }
    Ok(None)
}

/// The planned subtask a workflow step works on (ADR 0040), from the
/// workflow's own state.
fn subtask_of(
    c: &switchyard_storage::Connection,
    task: Uuid,
    step_key: Option<&str>,
) -> Result<Option<switchyard_tasks::context::ContextSubtask>, StorageError> {
    let Some((Some(n), _)) = step_key.map(switchyard_tasks::workflow::split_subtask) else { return Ok(None) };
    let Some(w) = switchyard_storage::workflows::find_workflow(c, task)? else { return Ok(None) };
    let state: switchyard_tasks::workflow::WorkflowState =
        serde_json::from_value(w.state).map_err(|e| StorageError::Corrupt(format!("workflow state: {e}")))?;
    let Some(s) = state.plan.get(n.saturating_sub(1) as usize) else { return Ok(None) };
    Ok(Some(switchyard_tasks::context::ContextSubtask {
        number: n,
        of: u32::try_from(state.plan.len()).unwrap_or(u32::MAX),
        title: s.title.clone(),
        description: s.description.clone(),
        acceptance_criteria: s.acceptance_criteria.clone(),
        done: state.plan.iter().filter(|p| p.done).map(|p| p.title.clone()).collect(),
    }))
}
