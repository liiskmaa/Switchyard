//! Native coding-agent integration for Switchyard Core.
//!
//! * [`model`] — vendor-neutral types: providers, capabilities, session
//!   states and their legal transitions, approval statuses.
//! * [`event`] — what an adapter reports to Core ([`AdapterOutput`]):
//!   durable agent events, ephemeral live output and permission requests.
//! * [`process`] — supervised child processes: controlled environment, no
//!   shell, bounded line reading, graceful-then-forced termination.
//! * [`session`] — the provider-neutral handle Core uses to drive any adapter.
//! * [`models`] — the model choices each installed CLI offers, and their validation.
//! * [`profiles`] — provider/model capability profiles and capability-aware selection.
//! * [`claude`] — the Claude Code adapter. Claude's wire protocol types are
//!   private to that module; nothing outside it sees raw Claude JSON.
//! * [`codex`] — the OpenAI Codex adapter (app-server JSON-RPC), likewise
//!   self-contained.
//! * [`acp`] — the Agent Client Protocol adapter (Gemini CLI first).

pub mod acp;
pub mod claude;
pub mod codex;
pub mod event;
pub mod failure;
pub mod model;
pub mod models;
pub mod process;
pub mod profiles;
pub mod session;

pub use event::{
    AdapterOutput, AgentEvent, LiveChunk, LiveKind, OutputSize, PermissionRequest, RequestRecord,
    RequestStats, TokenUsage, ToolOutcome, target_fingerprint,
};
pub use model::{
    AgentProvider, ApprovalStatus, Capabilities, DecisionSource, PermissionDecision, SessionAccess,
    SessionState, StateError, Support,
};
pub use models::{ModelCatalog, ModelOption};
pub use session::{AgentSession, ExitReport, SessionError, SessionUpdate};

/// Classifies a permission request with the adapter that produced it.
pub fn classify(provider: AgentProvider, request: &PermissionRequest) -> switchyard_policy::Operation {
    match provider {
        AgentProvider::ClaudeCode => claude::classify(request),
        AgentProvider::Codex => codex::classify(request),
        AgentProvider::Gemini => acp::classify(request),
    }
}

/// What the provider's adapter supports (ADR 0022).
pub fn capabilities(provider: AgentProvider) -> Capabilities {
    match provider {
        AgentProvider::ClaudeCode => claude::capabilities(),
        AgentProvider::Codex => codex::capabilities(),
        AgentProvider::Gemini => acp::capabilities(),
    }
}

/// Command-ledger fields (ADR 0051) the provider's CLI does not expose, as verified
/// against its recorded transcripts. The ledger shows these as "not exposed by the
/// CLI", never as zero or empty.
pub fn command_fields_not_exposed(provider: AgentProvider) -> &'static [&'static str] {
    match provider {
        // Bash results carry stdout/stderr but no timing; a non-zero exit is named in
        // an error result's text ("Exit code N", verified 2.1.337), a zero exit is not
        // reported; commands run in the session's directory.
        AgentProvider::ClaudeCode => &["exit_code_on_success", "run_ms", "cwd"],
        // `aggregatedOutput` merges both streams.
        AgentProvider::Codex => &["stderr"],
        // A tool call has a title, a status and text content only.
        AgentProvider::Gemini => &["exit_code", "run_ms", "stderr"],
    }
}

/// Display name for a provider.
pub fn display_name(provider: AgentProvider) -> &'static str {
    match provider {
        AgentProvider::ClaudeCode => "Claude Code",
        AgentProvider::Codex => "Codex",
        AgentProvider::Gemini => "Gemini",
    }
}

/// CLI version each adapter was verified against.
pub fn tested_version(provider: AgentProvider) -> &'static str {
    match provider {
        AgentProvider::ClaudeCode => claude::TESTED_VERSION,
        AgentProvider::Codex => codex::TESTED_VERSION,
        AgentProvider::Gemini => acp::TESTED_VERSION,
    }
}
