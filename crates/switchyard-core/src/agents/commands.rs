//! The command ledger (ADR 0051): a session's tool calls paired from the journal's
//! `agent.tool_started` / `agent.tool_completed` / `agent.tool_failed` events. A
//! projection only: nothing is stored twice, so it is the same after a restart.

use std::collections::HashMap;

use switchyard_events::{DomainEvent, EventEnvelope, EventFilter, ToolDetail};
use switchyard_protocol::ProtocolError;
use switchyard_protocol::methods::{CommandRecord, CommandsListParams, CommandsListResult};

use super::AgentService;
use switchyard_events::EventBus;

pub(crate) const TOOL_EVENTS: [&str; 3] = ["agent.tool_started", "agent.tool_completed", "agent.tool_failed"];
const DEFAULT_LIMIT: u32 = 200;
const MAX_LIMIT: u32 = 1000;
const PAGE: u32 = 1000;

/// Pairs tool events (oldest first) into calls. Calls without an end are
/// `running` while the session is `live`, `unfinished` otherwise.
pub(crate) fn project(events: &[EventEnvelope], live: bool, now_ms: i64) -> Vec<CommandRecord> {
    let mut calls: Vec<CommandRecord> = Vec::new();
    let mut open: HashMap<String, usize> = HashMap::new();
    for e in events {
        let Ok(event) = e.decode() else { continue };
        match event {
            DomainEvent::AgentToolStarted {
                tool_use_id,
                tool_name,
                input,
                input_truncated,
                command,
                cwd,
                ..
            } => {
                open.insert(tool_use_id.clone(), calls.len());
                calls.push(CommandRecord {
                    call_id: tool_use_id,
                    tool: tool_name,
                    command,
                    cwd,
                    input,
                    input_truncated,
                    started_at_ms: e.occurred_at_ms,
                    ended_at_ms: None,
                    duration_ms: None,
                    run_ms: None,
                    exit_code: None,
                    status: String::new(),
                    output: None,
                    stderr: None,
                    output_truncated: false,
                });
            }
            DomainEvent::AgentToolCompleted { tool_use_id, output, output_truncated, detail, .. } => {
                finish(
                    &mut calls,
                    &mut open,
                    &tool_use_id,
                    e.occurred_at_ms,
                    "succeeded",
                    output,
                    output_truncated,
                    detail,
                );
            }
            DomainEvent::AgentToolFailed {
                tool_use_id, output, output_truncated, rejected, detail, ..
            } => {
                let status = if rejected { "rejected" } else { "failed" };
                finish(
                    &mut calls,
                    &mut open,
                    &tool_use_id,
                    e.occurred_at_ms,
                    status,
                    output,
                    output_truncated,
                    detail,
                );
            }
            _ => {}
        }
    }
    for c in calls.iter_mut().filter(|c| c.status.is_empty()) {
        if live {
            c.status = "running".into();
            c.duration_ms = u64::try_from(now_ms - c.started_at_ms).ok();
        } else {
            c.status = "unfinished".into();
        }
    }
    calls
}

#[allow(clippy::too_many_arguments)]
fn finish(
    calls: &mut [CommandRecord],
    open: &mut HashMap<String, usize>,
    id: &str,
    at: i64,
    status: &str,
    output: String,
    output_truncated: bool,
    detail: ToolDetail,
) {
    // An end without a start (journaled before Core saw the start) is skipped.
    let Some(i) = open.remove(id) else { return };
    let Some(c) = calls.get_mut(i) else { return };
    c.ended_at_ms = Some(at);
    c.duration_ms = detail.duration_ms.or_else(|| u64::try_from(at - c.started_at_ms).ok());
    c.run_ms = detail.run_ms;
    c.exit_code = detail.exit_code;
    c.status = status.into();
    c.output = Some(output);
    c.stderr = detail.stderr;
    c.output_truncated = output_truncated;
}

/// Every tool event of a session, oldest first.
pub(crate) async fn tool_events(
    bus: &EventBus,
    session_id: uuid::Uuid,
) -> Result<Vec<EventEnvelope>, ProtocolError> {
    let mut out = Vec::new();
    let mut after = 0;
    loop {
        let page = bus
            .read(EventFilter {
                after_seq: Some(after),
                session_id: Some(session_id),
                event_types: TOOL_EVENTS.iter().map(|s| (*s).to_owned()).collect(),
                limit: PAGE,
                ..Default::default()
            })
            .await
            .map_err(|e| crate::handlers::errors::internal("journal read failed", e))?;
        let full = page.len() == PAGE as usize;
        if let Some(last) = page.last() {
            after = last.seq;
        }
        out.extend(page);
        if !full {
            return Ok(out);
        }
    }
}

impl AgentService {
    /// `commands.list`: the session's ledger, newest `limit` calls.
    pub(crate) async fn commands(
        &self,
        bus: &EventBus,
        p: CommandsListParams,
    ) -> Result<CommandsListResult, ProtocolError> {
        let session = self.session(p.session_id).await?;
        let events = tool_events(bus, p.session_id).await?;
        let calls = project(&events, session.attached, switchyard_events::now_ms());
        let limit = p.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
        let total = u32::try_from(calls.len()).unwrap_or(u32::MAX);
        let skip = calls.len().saturating_sub(limit);
        let not_exposed = session
            .provider
            .parse::<switchyard_agents::AgentProvider>()
            .map(|pr| {
                switchyard_agents::command_fields_not_exposed(pr).iter().map(|s| (*s).to_owned()).collect()
            })
            .unwrap_or_default();
        Ok(CommandsListResult {
            session_id: p.session_id,
            provider: session.provider,
            not_exposed,
            total,
            commands: calls.into_iter().skip(skip).collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use serde_json::json;
    use switchyard_events::{EventContext, EventDraft};

    use super::*;

    fn env(seq: i64, at: i64, e: DomainEvent) -> EventEnvelope {
        let mut d = EventDraft::new(e, EventContext::default()).unwrap();
        d.occurred_at_ms = at;
        d.into_envelope(seq)
    }

    fn started(id: &str, cmd: &str) -> DomainEvent {
        DomainEvent::AgentToolStarted {
            tool_use_id: id.into(),
            tool_name: "shell".into(),
            input: json!({ "command": cmd }),
            input_truncated: false,
            command: Some(cmd.into()),
            cwd: Some("/w".into()),
            request_id: None,
            target: None,
        }
    }

    #[test]
    fn pairs_calls_and_measures_durations() {
        let evs = vec![
            env(1, 1_000, started("a", "cargo test")),
            env(2, 1_100, started("b", "ls")),
            env(
                3,
                1_150,
                DomainEvent::AgentToolCompleted {
                    tool_use_id: "b".into(),
                    tool_name: Some("shell".into()),
                    output: "x".into(),
                    output_truncated: false,
                    detail: ToolDetail { exit_code: Some(0), run_ms: Some(20), ..Default::default() },
                },
            ),
            env(
                4,
                61_000,
                DomainEvent::AgentToolFailed {
                    tool_use_id: "a".into(),
                    tool_name: Some("shell".into()),
                    output: "1 failed".into(),
                    output_truncated: false,
                    rejected: false,
                    detail: ToolDetail {
                        exit_code: Some(101),
                        duration_ms: Some(60_000),
                        ..Default::default()
                    },
                },
            ),
        ];
        let c = project(&evs, false, 99_999);
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].call_id.as_str(), c[0].status.as_str(), c[0].exit_code), ("a", "failed", Some(101)));
        assert_eq!(c[0].duration_ms, Some(60_000));
        assert_eq!(c[0].ended_at_ms, Some(61_000));
        // Without Core's own duration (older events) it is derived from the event times.
        assert_eq!((c[1].status.as_str(), c[1].duration_ms, c[1].run_ms), ("succeeded", Some(50), Some(20)));
        assert_eq!(c[1].cwd.as_deref(), Some("/w"));
    }

    #[test]
    fn open_calls_are_running_only_while_the_session_lives() {
        let evs = vec![env(1, 1_000, started("a", "sleep 100"))];
        let live = project(&evs, true, 31_000);
        assert_eq!((live[0].status.as_str(), live[0].duration_ms), ("running", Some(30_000)));
        let dead = project(&evs, false, 31_000);
        assert_eq!((dead[0].status.as_str(), dead[0].duration_ms), ("unfinished", None));
    }

    #[test]
    fn rejected_calls_and_orphan_ends() {
        let evs = vec![
            env(1, 1, started("a", "rm -rf x")),
            env(
                2,
                2,
                DomainEvent::AgentToolFailed {
                    tool_use_id: "a".into(),
                    tool_name: None,
                    output: "denied".into(),
                    output_truncated: false,
                    rejected: true,
                    detail: ToolDetail::default(),
                },
            ),
            env(
                3,
                3,
                DomainEvent::AgentToolCompleted {
                    tool_use_id: "zzz".into(),
                    tool_name: None,
                    output: String::new(),
                    output_truncated: false,
                    detail: ToolDetail::default(),
                },
            ),
        ];
        let c = project(&evs, false, 4);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].status, "rejected");
    }
}
