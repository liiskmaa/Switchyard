//! What adapters report to Core, in vendor-neutral terms.

use serde::{Deserialize, Serialize};
use serde_json::Value;
pub use switchyard_events::{FailureKind, ProviderFailure};

/// Upper bound for text kept in a durable event (assistant message, tool
/// output summary). Longer content is truncated and flagged.
pub const MAX_DURABLE_TEXT: usize = 8 * 1024;
/// Upper bound for an agent's own text (an assistant message, a turn's
/// result) kept in a durable event. Supervisors' directives and workers'
/// reports are parsed from it, so it must hold a whole plan for a large
/// objective, well above `MAX_DIRECTIVE_BYTES` / `MAX_REPORT_BYTES`.
pub const MAX_DURABLE_MESSAGE: usize = 64 * 1024;
/// Upper bound for serialized tool input kept in a durable event.
pub const MAX_DURABLE_INPUT: usize = 16 * 1024;

/// Truncates `text` to at most `max` bytes on a char boundary.
pub fn truncate(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

/// Headings that start the changing part of Switchyard's own prompts: the task
/// context's "# This task" and a supervisor's "# This turn" (ADR 0063: the
/// fixed instructions come first so fresh sessions share a cached prefix).
pub const PROMPT_STATE_HEADINGS: [&str; 2] = ["\n# This task\n", "\n# This turn\n"];

/// What the journal keeps of a prompt (`agent.turn_started`), at most about
/// `max` bytes: its first line and, for a prompt with a state heading
/// ([`PROMPT_STATE_HEADINGS`]), the part from that heading on instead of the
/// fixed instructions before it, so the record shows what this turn was about.
/// Otherwise the start of the prompt. `true` when anything was left out.
pub fn prompt_preview(text: &str, max: usize) -> (String, bool) {
    let Some(at) = PROMPT_STATE_HEADINGS.iter().filter_map(|h| text.find(h)).min() else {
        return truncate(text, max);
    };
    let first = text.lines().next().unwrap_or_default();
    let head = format!("{first}\n[fixed instructions left out of this record]\n");
    let (rest, _) = truncate(&text[at + 1..], max.saturating_sub(head.len()));
    (format!("{head}{rest}"), true)
}

/// Truncates `text` to about `max` bytes keeping its start **and** its end
/// (where errors and test summaries usually are), with a marker naming what was
/// left out.
pub fn truncate_middle(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let half = max / 2;
    let mut head = half;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - half;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    let omitted = tail - head;
    (format!("{}\n… [{omitted} bytes omitted] …\n{}", &text[..head], &text[tail..]), true)
}

/// Bounds a JSON value's serialized size. Oversized values are replaced by a
/// truncated string preview.
pub fn bound_json(value: &Value, max: usize) -> (Value, bool) {
    let serialized = value.to_string();
    if serialized.len() <= max {
        return (value.clone(), false);
    }
    let (preview, _) = truncate(&serialized, max);
    (Value::String(preview), true)
}

/// Token counts for one turn, as reported by the agent.
///
/// `input_tokens` is every prompt token of the turn: cache reads
/// (`cached_input_tokens`) and cache writes (`cache_write_tokens`) included.
/// What remains is uncached input. `total_tokens` is the provider's own total.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    /// Part of `input_tokens` served from the provider's cache.
    pub cached_input_tokens: u64,
    /// Part of `input_tokens` written to the provider's cache (Claude's
    /// `cacheCreationInputTokens`, Codex's `cacheWriteInputTokens`); `None`
    /// when the provider did not report it. Added by ADR 0058.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    pub output_tokens: u64,
    /// Reasoning tokens, 0 when unreported. Kept for events journaled before
    /// `reasoning_tokens`; read that instead.
    pub reasoning_output_tokens: u64,
    /// Reasoning tokens as the provider reported them; `None` when it did not.
    /// Claude and Codex count them inside `output_tokens`; Gemini 0.70.0
    /// reports them outside its `totalTokens`. Never added to any total.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    pub total_tokens: u64,
}

/// The model requests of one turn, observed as they happened (ADR 0058):
/// their number, the largest context one of them read, and their input-side
/// counts. Output is not here: Claude streams only partial output counts per
/// request, so a turn's output comes from its final usage alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RequestStats {
    pub requests: u32,
    /// The largest prompt (input with cache reads and writes) of one request.
    pub max_context_tokens: u64,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
}

impl RequestStats {
    /// Adds one request's input-side counts (`input` includes cache reads and writes).
    pub fn add(&mut self, input: u64, cached: u64, cache_write: Option<u64>) {
        self.requests += 1;
        self.max_context_tokens = self.max_context_tokens.max(input);
        self.input_tokens += input;
        self.cached_input_tokens += cached;
        if let Some(w) = cache_write {
            self.cache_write_tokens = Some(self.cache_write_tokens.unwrap_or(0) + w);
        }
    }
}

/// One model request as the provider reported it (ADR 0061). A field is `None`
/// when the provider did not report it; nothing is estimated.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RequestRecord {
    /// 1-based position in the turn, in the order the requests were first seen.
    pub index: u32,
    /// The provider's id for the request (Claude's message id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Prompt tokens, cache reads and writes included: the context the request read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    /// Time from the request's start to its last token, as the adapter observed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Made by a sub-agent inside the turn (Claude's `parent_tool_use_id`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sidechain: bool,
}

/// Size of a tool result before truncation (ADR 0061).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OutputSize {
    pub bytes: u64,
    pub lines: u64,
}

impl OutputSize {
    /// Size of `parts` together (stdout and stderr): bytes, and lines counting
    /// an unterminated last line.
    pub fn of(parts: &[&str]) -> Self {
        let mut s = Self::default();
        for p in parts {
            s.bytes += p.len() as u64;
            s.lines += p.lines().count() as u64;
        }
        s
    }
}

/// A file target's fingerprint (ADR 0061): `kind` (`read`/`write`) and the path,
/// relative to the session's working directory when inside it, hashed with
/// SHA-256 and cut to 16 hex digits. Groups repeated operations on the same
/// file across sessions and worktrees; holds no content. `None` for an empty path.
pub fn target_fingerprint(kind: &str, path: &str, cwd: Option<&str>) -> Option<String> {
    use sha2::{Digest, Sha256};
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    let rel = cwd
        .map(|c| c.trim_end_matches('/'))
        .filter(|c| !c.is_empty())
        .and_then(|c| path.strip_prefix(c).and_then(|r| r.strip_prefix('/')))
        .unwrap_or(path);
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    let normalized = if rel.starts_with('/') { format!("/{}", parts.join("/")) } else { parts.join("/") };
    let digest = Sha256::digest(format!("switchyard-target-v1\0{kind}\0{normalized}").as_bytes());
    Some(digest.iter().take(8).map(|b| format!("{b:02x}")).collect())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutcome {
    Succeeded,
    Failed,
    /// The tool did not run because permission was denied or the turn was
    /// interrupted before it ran.
    Rejected,
}

/// Durable, normalized agent activity. Each becomes one journal event.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// The agent finished its handshake and reported its native identity.
    Ready { native_session_id: String, model: Option<String>, cwd: Option<String>, tools: Vec<String> },
    /// A complete assistant text message (never individual tokens).
    Message { message_id: Option<String>, text: String, truncated: bool },
    ToolStarted {
        tool_use_id: String,
        tool_name: String,
        input: Value,
        input_truncated: bool,
        /// The command line of a shell tool, when the CLI exposes it.
        command: Option<String>,
        /// The command's working directory, when the CLI reports one per command.
        cwd: Option<String>,
        /// The model request that issued the call (Claude's message id), when the
        /// protocol names it. Diagnostics only (ADR 0061).
        request_id: Option<String>,
        /// Fingerprint of the file the call reads or writes ([`target_fingerprint`]),
        /// when the target is a single file path. Diagnostics only (ADR 0061).
        target: Option<String>,
    },
    ToolFinished {
        tool_use_id: String,
        tool_name: Option<String>,
        outcome: ToolOutcome,
        /// The tool's output (a command's stdout, or its combined output when
        /// the CLI does not separate the streams). Head and tail kept.
        output: String,
        output_truncated: bool,
        /// A command's exit code, when the CLI reports it.
        exit_code: Option<i64>,
        /// Execution time the CLI reported for the command itself.
        run_ms: Option<u64>,
        /// A command's stderr, when the CLI reports it separately.
        stderr: Option<String>,
        /// Size of the whole result as the CLI returned it (stdout and stderr),
        /// before truncation; `None` when the adapter has no result text.
        size: Option<OutputSize>,
    },
    /// One model request finished (ADR 0061). Diagnostics: the turn's own
    /// `usage` and `requests` stay the accounting.
    RequestCompleted(Box<RequestRecord>),
    /// The CLI compacted the conversation (ADR 0061).
    Compacted {
        /// `auto` or `manual`, as the CLI reported it.
        trigger: Option<String>,
        /// Context tokens before and after, as the CLI reported them; never derived.
        pre_tokens: Option<u64>,
        post_tokens: Option<u64>,
        duration_ms: Option<u64>,
    },
    /// The agent finished a turn (successfully, with an error, or interrupted).
    TurnFinished {
        success: bool,
        interrupted: bool,
        stop_reason: Option<String>,
        /// Vendor detail such as Claude's `terminal_reason`.
        reason: Option<String>,
        duration_ms: Option<u64>,
        /// Running total the agent reports for the whole session so far (Claude's
        /// `total_cost_usd`; it carries across a resume). Not the cost of this turn.
        cost_usd: Option<f64>,
        /// Cost of this turn alone, when the agent reports it (Claude's
        /// `model_usage_since_last_result`). `None` when unreported, e.g. an aborted turn.
        turn_cost_usd: Option<f64>,
        /// Token counts for this turn, when the adapter reports them.
        usage: Option<TokenUsage>,
        /// The turn's model requests as they were observed (ADR 0058); `None`
        /// when the provider reports usage only at the end (Gemini).
        requests: Option<Box<RequestStats>>,
        num_turns: Option<u64>,
        result_text: Option<String>,
        /// Why the turn failed, classified from the CLI's typed error fields
        /// (ADR 0049). `None` when it did not fail or was interrupted.
        failure: Option<ProviderFailure>,
    },
    /// The agent acknowledged an interrupt request.
    InterruptAcknowledged,
    /// Vendor-reported problem that does not end the session (retries,
    /// malformed output lines).
    Warning { message: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveKind {
    /// Assistant text delta.
    Text,
    /// Extended-thinking delta (shown dimmed, if at all).
    Thinking,
    /// A new assistant message started (resets the in-progress buffer).
    MessageStart,
    /// The in-progress assistant message is complete.
    MessageStop,
}

/// Ephemeral output. Never journaled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveChunk {
    pub kind: LiveKind,
    pub text: String,
}

/// A permission request from the agent awaiting Switchyard's decision.
#[derive(Debug, Clone, PartialEq)]
pub struct PermissionRequest {
    /// The vendor's request id; echoed back with the decision.
    pub native_request_id: String,
    pub tool_name: String,
    pub tool_use_id: Option<String>,
    pub input: Value,
    pub description: Option<String>,
    /// Vendor-provided extra context (e.g. Claude permission suggestions).
    pub details: Value,
}

/// Everything an adapter session reports, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum AdapterOutput {
    Event(AgentEvent),
    Live(LiveChunk),
    PermissionRequested(PermissionRequest),
    /// The agent withdrew an unanswered permission request.
    PermissionCancelled {
        native_request_id: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prompt_record_keeps_its_first_line_and_the_changing_part() {
        let fixed = "x".repeat(10_000);
        let p = format!("SWITCHYARD TASK CONTEXT v13\n{fixed}\n# This task\nASSIGNMENT-ID\n");
        let (r, cut) = prompt_preview(&p, 4096);
        assert!(cut && r.len() <= 4096, "{}", r.len());
        assert!(r.starts_with("SWITCHYARD TASK CONTEXT v13\n[fixed instructions left out"));
        assert!(r.contains("# This task\nASSIGNMENT-ID") && !r.contains("xxx"));
        // Without a heading: the start, as before.
        assert_eq!(prompt_preview("hello", 4096), ("hello".to_owned(), false));
        assert_eq!(prompt_preview(&fixed, 10), ("x".repeat(10), true));
    }

    #[test]
    fn truncation_respects_char_boundaries() {
        let (t, cut) = truncate("héllo", 2);
        assert_eq!((t.as_str(), cut), ("h", true));
        assert_eq!(truncate("abc", 10), ("abc".to_owned(), false));
        let (v, cut) = bound_json(&serde_json::json!({"k": "x".repeat(100)}), 20);
        assert!(cut && v.as_str().is_some_and(|s| s.len() <= 20));
    }
}
