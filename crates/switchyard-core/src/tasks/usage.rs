//! A task's token use and cost, from the journal: the sum of
//! `agent.turn_completed` usage over every session that worked on it.

use std::collections::BTreeSet;

use serde_json::Value;
use switchyard_events::EventFilter;
use switchyard_protocol::methods::TaskUsage;
use switchyard_storage::sessions::SessionFilter;
use switchyard_storage::tasks as store;
use switchyard_storage::workflows as wf_store;
use switchyard_storage::{Connection, StorageError};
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

/// The sessions that worked on the task.
fn sessions(c: &Connection, task: Uuid) -> Result<BTreeSet<Uuid>, StorageError> {
    let mut out = BTreeSet::new();
    for t in task_tree(c, task)? {
        for a in store::assignments_for_task(c, t)? {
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
    if let Some(ws) = switchyard_storage::supervisor::get(c, task)?.and_then(|r| r.workspace_id) {
        let filter = SessionFilter { project_id: None, workspace_id: Some(ws), live_only: false };
        out.extend(switchyard_storage::sessions::list(c, filter, 10_000)?.into_iter().map(|s| s.id));
    }
    Ok(out)
}

pub(super) fn task_usage(c: &Connection, task: Uuid) -> Result<TaskUsage, StorageError> {
    let mut u = TaskUsage::default();
    let mut cost = None::<f64>;
    for s in sessions(c, task)? {
        u.sessions += 1;
        let turns = switchyard_storage::events::read(
            c,
            &EventFilter {
                session_id: Some(s),
                event_types: vec!["agent.turn_completed".into()],
                limit: 100_000,
                ..EventFilter::default()
            },
        )?;
        for e in turns {
            u.turns += 1;
            let n = |k: &str| e.payload.get("usage").and_then(|x| x.get(k)).and_then(Value::as_u64);
            match n("total_tokens") {
                Some(total) => {
                    u.total_tokens += total;
                    u.input_tokens += n("input_tokens").unwrap_or(0);
                    u.cached_input_tokens += n("cached_input_tokens").unwrap_or(0);
                    u.output_tokens += n("output_tokens").unwrap_or(0);
                }
                None => u.turns_without_tokens += 1,
            }
            if let Some(c) = e.payload.get("turn_cost_usd").and_then(Value::as_f64) {
                cost = Some(cost.unwrap_or(0.0) + c);
            }
        }
    }
    u.cost_usd = cost;
    Ok(u)
}
