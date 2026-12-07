//! A task's usage from the journal (ADR 0053): every turn of every session that
//! worked on it, attributed to the member, role, team task, provider and model
//! Core's records name. Nothing is stored: the same journal gives the same
//! figures after a restart, and each turn is read once.

use std::collections::{BTreeSet, HashMap};

use serde_json::Value;
use switchyard_events::EventFilter;
use switchyard_protocol::methods::TaskUsage;
use switchyard_storage::sessions::SessionFilter;
use switchyard_storage::tasks::{self as store, AssignmentRecord};
use switchyard_storage::workflows as wf_store;
use switchyard_storage::{Connection, StorageError};
use switchyard_tasks::AssignmentStatus;
use switchyard_tasks::organization::OrgState;
use switchyard_tasks::usage::{self as acct, Breakdown, Owner, SessionEvent, SessionUsage, Tokens};
use uuid::Uuid;

/// The task and every task below it (workflow plans, team subtasks).
fn task_tree(c: &Connection, root: Uuid) -> Result<Vec<Uuid>, StorageError> {
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() && out.len() < 500 {
        for child in store::child_task_ids(c, out[i])? {
            if !out.contains(&child) {
                out.push(child);
            }
        }
        i += 1;
    }
    Ok(out)
}

/// The sessions that worked on the task: a set, so each is counted once.
fn sessions(c: &Connection, task: Uuid, tree: &[Uuid]) -> Result<BTreeSet<Uuid>, StorageError> {
    let mut out = BTreeSet::new();
    for t in tree {
        for a in store::assignments_for_task(c, *t)? {
            out.extend(a.session_id);
        }
    }
    // Sessions without an assignment: a team's supervisors in the task's
    // workspace while its workflow ran (a later task may reuse the workspace),
    // and the side workspace's read-only sessions.
    if let Some(w) = wf_store::find_workflow(c, task)?
        && let Some(ws) = w.workspace_id
    {
        let end = w.ended_at_ms.unwrap_or(i64::MAX);
        let filter = SessionFilter { project_id: None, workspace_id: Some(ws), live_only: false };
        for s in switchyard_storage::sessions::list(c, filter, 10_000)? {
            if s.started_at_ms >= w.created_at_ms && s.started_at_ms <= end {
                out.insert(s.id);
            }
        }
    }
    if let Some(ws) = side_workspace(c, task)? {
        let filter = SessionFilter { project_id: None, workspace_id: Some(ws), live_only: false };
        out.extend(switchyard_storage::sessions::list(c, filter, 10_000)?.into_iter().map(|s| s.id));
    }
    Ok(out)
}

fn side_workspace(c: &Connection, task: Uuid) -> Result<Option<Uuid>, StorageError> {
    Ok(switchyard_storage::supervisor::get(c, task)?.and_then(|r| r.workspace_id))
}

fn read(c: &Connection, filter: EventFilter) -> Result<Vec<switchyard_events::EventEnvelope>, StorageError> {
    switchyard_storage::events::read(c, &EventFilter { limit: 100_000, ..filter })
}

/// The team task key of an `org:<key>#n` assignment.
fn org_key(step_key: Option<&str>) -> Option<String> {
    let k = step_key?.strip_prefix("org:")?;
    Some(k.rsplit_once('#').map_or(k, |(key, _)| key).to_owned())
}

/// The member of each team assignment, from `organization.work_started`,
/// journaled in the same transaction as the assignment. Events with an
/// `assignment_id` name it; older ones are matched in order (the n-th work turn
/// on a team task is its n-th `org:` assignment: both are written together or
/// not at all).
fn members(
    c: &Connection,
    root: Uuid,
    org: &[&AssignmentRecord],
) -> Result<HashMap<Uuid, String>, StorageError> {
    let mut out = HashMap::new();
    let started = read(
        c,
        EventFilter {
            task_id: Some(root),
            event_types: vec!["organization.work_started".into()],
            ..EventFilter::default()
        },
    )?;
    let mut by_order: HashMap<String, Vec<String>> = HashMap::new();
    for e in &started {
        let (Some(key), Some(agent)) =
            (e.payload.get("key").and_then(Value::as_str), e.payload.get("agent").and_then(Value::as_str))
        else {
            continue;
        };
        match e.payload.get("assignment_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()) {
            Some(id) => {
                out.insert(id, agent.to_owned());
            }
            None => by_order.entry(key.to_owned()).or_default().push(agent.to_owned()),
        }
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    for a in org {
        if out.contains_key(&a.id) {
            continue;
        }
        let Some(key) = org_key(a.step_key.as_deref()) else { continue };
        let n = seen.entry(key.clone()).or_default();
        if let Some(agent) = by_order.get(&key).and_then(|v| v.get(*n)) {
            out.insert(a.id, agent.clone());
        }
        *n += 1;
    }
    Ok(out)
}

/// Every turn of the task's sessions, attributed and grouped.
pub(super) fn breakdown(c: &Connection, root: Uuid) -> Result<Breakdown, StorageError> {
    let tree = task_tree(c, root)?;
    let org_rec = switchyard_storage::organizations::for_task(c, root)?;
    let team: Option<OrgState> = org_rec.as_ref().and_then(|r| serde_json::from_value(r.state.clone()).ok());
    // Assignments, and whether each repeats one that failed on the same task.
    let mut assignments: HashMap<Uuid, (AssignmentRecord, bool)> = HashMap::new();
    for t in &tree {
        let list = store::assignments_for_task(c, *t)?;
        for (i, a) in list.iter().enumerate() {
            // The same role's work again after it failed (a review after a
            // failed implementation is not a retry).
            let retry = list[..i]
                .iter()
                .rev()
                .find(|p| p.role == a.role)
                .is_some_and(|p| p.status == AssignmentStatus::Failed);
            assignments.insert(a.id, (a.clone(), retry));
        }
    }
    let org: Vec<&AssignmentRecord> = {
        let mut v: Vec<&AssignmentRecord> = assignments
            .values()
            .map(|(a, _)| a)
            .filter(|a| a.step_key.as_deref().is_some_and(|k| k.starts_with("org:")))
            .collect();
        v.sort_by_key(|a| (a.created_at_ms, a.id));
        v
    };
    let member = match &org_rec {
        Some(r) => members(c, r.task_id, &org)?,
        None => HashMap::new(),
    };
    // Where each assignment's turns begin in its session's journal.
    let mut starts: HashMap<Uuid, Vec<(i64, Uuid)>> = HashMap::new();
    for t in &tree {
        for e in read(
            c,
            EventFilter {
                task_id: Some(*t),
                event_types: vec!["task.assignment_started".into()],
                ..EventFilter::default()
            },
        )? {
            let id = |k: &str| e.payload.get(k).and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
            if let (Some(a), Some(s)) = (id("assignment_id"), id("session_id"))
                && assignments.contains_key(&a)
            {
                starts.entry(s).or_default().push((e.seq, a));
            }
        }
    }
    let side = side_workspace(c, root)?;
    let mut rows = Vec::new();
    for s in sessions(c, root, &tree)? {
        let rec = switchyard_storage::sessions::get(c, s)?;
        let events = read(
            c,
            EventFilter {
                session_id: Some(s),
                event_types: vec!["agent.turn_started".into(), "agent.turn_completed".into()],
                ..EventFilter::default()
            },
        )?;
        let live = rec.state.is_live();
        let provider = rec.provider.as_str().to_owned();
        let mut segs = starts.remove(&s).unwrap_or_default();
        segs.sort_unstable();
        if segs.is_empty() {
            let (owner, supervisor) = match &team {
                _ if side.is_some() && rec.workspace_id == side => {
                    (Owner { role: "check".into(), ..Owner::default() }, false)
                }
                Some(state) => {
                    let agent =
                        state.supervisor_sessions.get(&s).cloned().or_else(|| {
                            state.sessions.iter().find(|(_, v)| **v == s).map(|(k, _)| k.clone())
                        });
                    let lead =
                        agent.as_deref().and_then(|k| state.agent(k)).is_some_and(|a| a.reports_to.is_none());
                    match agent {
                        Some(_) => {
                            let role = if lead { "lead" } else { "supervisor" };
                            (Owner { agent, role: role.into(), ..Owner::default() }, true)
                        }
                        // A team that records its supervisors: some other session (an operator's).
                        None if !state.supervisor_sessions.is_empty() => {
                            (Owner { role: "other".into(), ..Owner::default() }, false)
                        }
                        // Recorded before supervisor sessions were: a supervisor, member unknown.
                        None => (Owner { role: "supervisor".into(), ..Owner::default() }, true),
                    }
                }
                None => (Owner { role: "other".into(), ..Owner::default() }, false),
            };
            let mut turns = acct::turns(&session_events(&events), live);
            if supervisor {
                acct::mark_retries(&mut turns);
            }
            rows.push(row(s, Owner { provider, model: rec.model.clone(), ..owner }, &turns));
            continue;
        }
        // One segment per assignment the session worked on (a resumed session
        // can serve several turns of the same task), in journal order.
        for (i, (from, aid)) in segs.iter().enumerate() {
            let to = segs.get(i + 1).map_or(i64::MAX, |n| n.0);
            let first = if i == 0 { i64::MIN } else { *from };
            let part: Vec<_> = events.iter().filter(|e| e.seq > first && e.seq <= to).cloned().collect();
            let Some((a, retry)) = assignments.get(aid) else { continue };
            let last = i + 1 == segs.len();
            let mut turns = acct::turns(&session_events(&part), live && last);
            if *retry && let Some(t) = turns.first_mut() {
                t.retry = true;
            }
            let owner = Owner {
                agent: member.get(aid).cloned(),
                role: a.role.as_str().to_owned(),
                task: org_key(a.step_key.as_deref()),
                provider: provider.clone(),
                model: rec.model.clone().or_else(|| a.model.clone()),
            };
            rows.push(row(s, owner, &turns));
        }
    }
    Ok(acct::breakdown(rows))
}

fn session_events(events: &[switchyard_events::EventEnvelope]) -> Vec<SessionEvent> {
    events
        .iter()
        .map(|e| match e.event_type.as_str() {
            "agent.turn_started" => SessionEvent::Started,
            _ => SessionEvent::Completed {
                success: e.payload.get("success").and_then(Value::as_bool).unwrap_or(false),
                interrupted: e.payload.get("interrupted").and_then(Value::as_bool).unwrap_or(false),
                tokens: Tokens::from_usage(e.payload.get("usage")),
                cost_usd: e.payload.get("turn_cost_usd").and_then(Value::as_f64),
                requests: acct::Requests::from_value(e.payload.get("requests")),
            },
        })
        .collect()
}

fn row(session_id: Uuid, owner: Owner, turns: &[acct::Turn]) -> SessionUsage {
    let mut totals = acct::Totals::default();
    for t in turns {
        totals.add(t);
    }
    SessionUsage { session_id, owner, totals }
}

pub(super) fn task_usage(c: &Connection, task: Uuid) -> Result<TaskUsage, StorageError> {
    let b = breakdown(c, task)?;
    let sessions: BTreeSet<Uuid> = b.sessions.iter().map(|s| s.session_id).collect();
    let t = b.total;
    Ok(TaskUsage {
        input_tokens: t.input_tokens,
        cached_input_tokens: t.cached_input_tokens,
        output_tokens: t.output_tokens,
        total_tokens: t.total_tokens,
        cost_usd: t.estimated_cost_usd,
        turns: t.turns,
        turns_without_tokens: t.turns_without_tokens,
        sessions: sessions.len() as u32,
        totals: Some(t),
    })
}
