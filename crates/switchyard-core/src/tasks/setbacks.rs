//! Why a turn failed, read from the journal for the workflow and team
//! drivers (ADR 0049). The adapter classified it from the CLI's typed fields
//! and Core recorded it on `agent.turn_completed`; nothing here comes from
//! what an agent wrote.

use switchyard_agents::{AgentProvider, display_name};
use switchyard_events::{DomainEvent, EventFilter, FailureKind, TurnFailure};
use switchyard_storage::tasks::AssignmentRecord;
use switchyard_tasks::setback::Setback;
use uuid::Uuid;

use super::TaskService;

/// The setback a failure stands for: only failures that clear with time or
/// that only the user can fix. Any other failure keeps the ordinary handling
/// (one retry of a workflow step, the team's own retry).
pub(crate) fn setback(provider: AgentProvider, f: &TurnFailure) -> Option<Setback> {
    if !(f.kind.clears_with_time() || f.kind.needs_user()) {
        return None;
    }
    Some(Setback {
        provider: display_name(provider).into(),
        what: f.kind.describe().into(),
        message: f.message.clone(),
        retry_at_ms: f.retry_at_ms,
        reset_known: f.reset_known,
        remedy: remedy(provider, f.kind),
    })
}

/// What the user can do, naming only things they can actually do.
fn remedy(provider: AgentProvider, kind: FailureKind) -> Option<String> {
    let name = display_name(provider);
    Some(match (kind, provider) {
        (FailureKind::Auth, AgentProvider::ClaudeCode) => {
            "Sign Claude Code in again (run `claude` in a terminal and \
             use /login; with an API key, check ANTHROPIC_API_KEY where Switchyard starts)"
                .into()
        }
        (FailureKind::Auth, AgentProvider::Codex) => {
            "Sign Codex in again with `codex login` in a terminal".into()
        }
        (FailureKind::Auth, AgentProvider::Gemini) => {
            "Set a valid GEMINI_API_KEY where Switchyard starts, then restart Core in Settings".into()
        }
        (FailureKind::Billing, _) => format!("Add credits or raise the spend limit of the {name} account"),
        (FailureKind::Model, _) => format!(
            "Choose a model {name} can use for this role in the project's workflow settings, and start the task again"
        ),
        _ => return None,
    })
}

impl TaskService {
    /// The setback of the turn a session's `agent.turn_completed` at `seq` reported.
    pub(crate) async fn setback_at(&self, session: Uuid, seq: i64) -> Option<Setback> {
        let page = self
            .bus
            .read(EventFilter {
                after_seq: Some(seq - 1),
                session_id: Some(session),
                event_types: vec!["agent.turn_completed".into()],
                limit: 1,
                ..Default::default()
            })
            .await
            .ok()?;
        let event = page.first().filter(|e| e.seq == seq)?;
        let DomainEvent::AgentTurnCompleted { failure: Some(f), .. } = event.decode().ok()? else {
            return None;
        };
        self.setback_for(session, &f).await
    }

    /// The setback `f` stands for on `session`'s provider.
    pub(crate) async fn setback_for(&self, session: Uuid, f: &TurnFailure) -> Option<Setback> {
        let provider =
            self.storage.call(move |c| switchyard_storage::sessions::get(c, session)).await.ok()?.provider;
        setback(provider, f)
    }

    /// The setback of the failed turn that ended assignment `a`: the event
    /// its reaction processed last (`reactor.rs::on_turn`).
    pub(crate) async fn setback_of(&self, a: &AssignmentRecord) -> Option<Setback> {
        self.setback_at(a.session_id?, a.last_event_seq).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(kind: FailureKind) -> TurnFailure {
        TurnFailure { kind, retry_at_ms: Some(1), reset_known: true, message: "m".into() }
    }

    #[test]
    fn only_failures_outside_the_work_are_setbacks() {
        assert!(setback(AgentProvider::ClaudeCode, &f(FailureKind::UsageLimit)).is_some());
        assert!(setback(AgentProvider::Codex, &f(FailureKind::Overloaded)).is_some());
        assert!(setback(AgentProvider::ClaudeCode, &f(FailureKind::Other)).is_none());
        assert!(setback(AgentProvider::ClaudeCode, &f(FailureKind::ContextWindow)).is_none());
        let auth = setback(AgentProvider::Codex, &f(FailureKind::Auth)).unwrap();
        assert!(auth.remedy.unwrap().contains("codex login"));
        assert_eq!(auth.provider, "Codex");
    }
}
