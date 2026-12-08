//! Claude Code stream-json wire format (private to the adapter).
//!
//! Parsing is deliberately lenient: each line is decoded as untyped JSON and
//! only the fields Switchyard relies on are read. Unknown message types and
//! extra fields are ignored, so additive CLI changes do not break sessions.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use serde_json::{Value, json};

use crate::event::{
    AdapterOutput, AgentEvent, FailureKind, LiveChunk, LiveKind, MAX_DURABLE_INPUT, MAX_DURABLE_MESSAGE,
    MAX_DURABLE_TEXT, OutputSize, PermissionRequest, ProviderFailure, RequestRecord, RequestStats,
    ToolOutcome, bound_json, target_fingerprint, truncate, truncate_middle,
};
use crate::failure;
use crate::model::PermissionDecision;

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// Converts Claude output lines into [`AdapterOutput`]s. One per session.
#[derive(Debug, Default)]
pub struct Normalizer {
    ready: bool,
    native_session_id: Option<String>,
    /// tool_use_id → tool name, for completing tool events.
    tools: HashMap<String, String>,
    /// tool_use_ids whose permission was denied or cancelled.
    rejected: HashSet<String>,
    /// native permission request id → tool_use_id.
    pending_permissions: HashMap<String, Option<String>>,
    interrupt_ids: HashSet<String>,
    next_control_id: u64,
    /// The agent produced something (a message, streamed text, a tool call)
    /// since the current turn's `init`.
    turn_output: bool,
    /// The typed `error` of an assistant message in the current turn (an API
    /// error the CLI wrapped as a message: `rate_limit`, `authentication_failed`, …).
    turn_error: Option<String>,
    /// The latest `rate_limit_event` (ADR 0049).
    rate_limit: Option<RateLimit>,
    /// This turn's model requests by message id (ADR 0058): prompt tokens
    /// (cache reads and writes included), cache reads, cache writes. A message
    /// is streamed in several lines with the same id; the last one counts.
    turn_requests: BTreeMap<String, (u64, u64, Option<u64>)>,
    /// Per-request diagnostics (ADR 0061), reset with every turn.
    diag: RequestDiag,
    /// The session's working directory (from `init`), for file-target fingerprints.
    cwd: Option<String>,
}

/// What the adapter tracks to report each model request once (ADR 0061).
#[derive(Debug, Default)]
struct RequestDiag {
    /// Message id → 1-based index, in the order first seen.
    index: HashMap<String, u32>,
    /// Requests already reported.
    reported: HashSet<String>,
    /// Requests made by a sub-agent.
    sidechain: HashSet<String>,
    /// The main thread's request being streamed, and when it started.
    open: Option<(String, Instant)>,
    /// The CLI's `status: requesting` for the next request.
    requesting_at: Option<Instant>,
    /// The CLI's `status: compacting`, until its `compact_boundary`.
    compacting_at: Option<Instant>,
}

impl RequestDiag {
    fn index_of(&mut self, id: &str) -> u32 {
        let next = u32::try_from(self.index.len()).unwrap_or(u32::MAX).saturating_add(1);
        *self.index.entry(id.to_owned()).or_insert(next)
    }
}

fn ms_since(t: Instant) -> u64 {
    u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Claude's `rate_limit_info`, as far as Switchyard reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RateLimit {
    /// `allowed`, `allowed_warning` or `rejected`.
    status: String,
    resets_at_ms: Option<i64>,
    /// `five_hour`, `seven_day`, `seven_day_opus`, `overage`, …
    window: Option<String>,
}

/// Unix seconds (as Claude sends them) or ms, to ms.
fn epoch_ms(v: &Value) -> Option<i64> {
    let n = v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))?;
    Some(if n < 100_000_000_000 { n * 1000 } else { n })
}

/// Claude's public assistant-message `error` kinds.
fn kind_of_error(e: &str) -> Option<FailureKind> {
    Some(match e {
        "authentication_failed"
        | "oauth_org_not_allowed"
        | "account_on_hold"
        | "verification_required"
        | "cloud_credential_error" => FailureKind::Auth,
        "billing_error" => FailureKind::Billing,
        "rate_limit" => FailureKind::RateLimit,
        "overloaded" | "server_error" => FailureKind::Overloaded,
        "model_not_found" => FailureKind::Model,
        _ => return None,
    })
}

/// Claude's finer `api_error` kinds on the result (verified in 2.1.332's schema).
fn kind_of_api_error(e: &str) -> Option<FailureKind> {
    Some(match e {
        "usage_limit_reached" => FailureKind::UsageLimit,
        "model_requires_usage_credits" | "long_context_credits_required" => FailureKind::Billing,
        "connection_failed"
        | "stream_idle_timeout"
        | "no_response"
        | "computer_slept"
        | "network_edge_blocked"
        | "tls_untrusted_ca"
        | "tls_cert_signature_failure" => FailureKind::Network,
        "stored_login_refused"
        | "oauth_refresh_store_refused"
        | "provider_credentials"
        | "gateway_signin_required"
        | "gateway_session_expired"
        | "api_key_auth_disabled"
        | "org_disabled_credential"
        | "invalid_credential_header" => FailureKind::Auth,
        "message_over_context_limit" => FailureKind::ContextWindow,
        _ => return None,
    })
}

impl Normalizer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn native_session_id(&self) -> Option<&str> {
        self.native_session_id.as_deref()
    }

    /// Records that a tool call will not run (permission denied/cancelled),
    /// so its error result is reported as `Rejected`, not `Failed`.
    pub fn mark_rejected(&mut self, native_request_id: &str) {
        if let Some(Some(tool_use_id)) = self.pending_permissions.remove(native_request_id) {
            self.rejected.insert(tool_use_id);
        }
    }

    pub fn is_pending_permission(&self, native_request_id: &str) -> bool {
        self.pending_permissions.contains_key(native_request_id)
    }

    /// Parses one stdout line.
    pub fn ingest(&mut self, line: &[u8]) -> Vec<AdapterOutput> {
        let message: Value = match serde_json::from_slice(line) {
            Ok(v @ Value::Object(_)) => v,
            Ok(_) | Err(_) => {
                let (preview, _) = truncate(&String::from_utf8_lossy(line), 200);
                return vec![AdapterOutput::Event(AgentEvent::Warning {
                    message: format!("unparseable output line: {preview}"),
                })];
            }
        };
        match message.get("type").and_then(Value::as_str) {
            Some("system") => self.system(&message),
            Some("stream_event") => self.stream_event(&message),
            Some("assistant") => self.assistant(&message),
            Some("user") => self.user(&message),
            Some("result") => self.result(&message),
            Some("control_request") => self.control_request(&message),
            Some("control_response") => self.control_response(&message),
            Some("control_cancel_request") => self.control_cancel(&message),
            Some("rate_limit_event") => self.rate_limit_event(&message),
            _ => Vec::new(),
        }
    }

    fn system(&mut self, m: &Value) -> Vec<AdapterOutput> {
        if m.get("subtype").and_then(Value::as_str) == Some("init") {
            self.turn_output = false;
            self.turn_error = None;
            if let Some(cwd) = str_field(m, "cwd") {
                self.cwd = Some(cwd);
            }
        }
        match m.get("subtype").and_then(Value::as_str) {
            // `init` is repeated at the start of every turn; report it once.
            Some("init") if !self.ready => {
                let Some(id) = str_field(m, "session_id") else { return Vec::new() };
                self.ready = true;
                self.native_session_id = Some(id.clone());
                let tools = m
                    .get("tools")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_owned)).collect())
                    .unwrap_or_default();
                vec![AdapterOutput::Event(AgentEvent::Ready {
                    native_session_id: id,
                    model: str_field(m, "model"),
                    cwd: str_field(m, "cwd"),
                    tools,
                })]
            }
            Some("status") => {
                match m.get("status").and_then(Value::as_str) {
                    Some("requesting") => self.diag.requesting_at = Some(Instant::now()),
                    Some("compacting") => self.diag.compacting_at = Some(Instant::now()),
                    _ => {}
                }
                Vec::new()
            }
            // Schema read from 2.1.337's SDK types (`compact_metadata.trigger`,
            // `pre_tokens`, optional `post_tokens`); not yet seen in a recording.
            Some("compact_boundary") => {
                let meta = m.get("compact_metadata").unwrap_or(&Value::Null);
                vec![AdapterOutput::Event(AgentEvent::Compacted {
                    trigger: str_field(meta, "trigger"),
                    pre_tokens: meta.get("pre_tokens").and_then(Value::as_u64),
                    post_tokens: meta.get("post_tokens").and_then(Value::as_u64),
                    duration_ms: self.diag.compacting_at.take().map(ms_since),
                })]
            }
            Some("api_retry") => vec![AdapterOutput::Event(AgentEvent::Warning {
                message: format!(
                    "API retry {}/{}: {}",
                    m.get("attempt").and_then(Value::as_u64).unwrap_or(0),
                    m.get("max_retries").and_then(Value::as_u64).unwrap_or(0),
                    str_field(m, "error").unwrap_or_else(|| "unknown error".into())
                ),
            })],
            _ => Vec::new(),
        }
    }

    fn stream_event(&mut self, m: &Value) -> Vec<AdapterOutput> {
        self.turn_output = true;
        // Sub-agent output (parent_tool_use_id set) is not streamed live.
        if m.get("parent_tool_use_id").is_some_and(|p| !p.is_null()) {
            return Vec::new();
        }
        let Some(event) = m.get("event") else { return Vec::new() };
        let live = |kind, text: &str| vec![AdapterOutput::Live(LiveChunk { kind, text: text.to_owned() })];
        match event.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                if let Some(id) = event.get("message").and_then(|msg| str_field(msg, "id")) {
                    self.diag.index_of(&id);
                    let started = self.diag.requesting_at.take().unwrap_or_else(Instant::now);
                    self.diag.open = Some((id, started));
                }
                live(LiveKind::MessageStart, "")
            }
            // The request's final usage (verified 2.1.322: its output tokens sum
            // to the turn's).
            Some("message_delta") => match self.diag.open.take() {
                Some((id, started)) => {
                    let usage = event.get("usage").unwrap_or(&Value::Null);
                    let rec = self.request_record(&id, Some(usage), Some(ms_since(started)));
                    vec![AdapterOutput::Event(AgentEvent::RequestCompleted(Box::new(rec)))]
                }
                None => Vec::new(),
            },
            Some("message_stop") => live(LiveKind::MessageStop, ""),
            Some("content_block_delta") => {
                let delta = event.get("delta").unwrap_or(&Value::Null);
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => delta
                        .get("text")
                        .and_then(Value::as_str)
                        .map(|t| live(LiveKind::Text, t))
                        .unwrap_or_default(),
                    Some("thinking_delta") => delta
                        .get("thinking")
                        .and_then(Value::as_str)
                        .map(|t| live(LiveKind::Thinking, t))
                        .unwrap_or_default(),
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    /// `rate_limit_event`: remembered for the turn's failure; a window that
    /// is nearly used up, or used up, is reported once as a warning.
    fn rate_limit_event(&mut self, m: &Value) -> Vec<AdapterOutput> {
        let Some(info) = m.get("rate_limit_info") else { return Vec::new() };
        let Some(status) = str_field(info, "status") else { return Vec::new() };
        let next = RateLimit {
            status,
            resets_at_ms: info.get("resetsAt").and_then(epoch_ms),
            window: str_field(info, "rateLimitType"),
        };
        let changed =
            self.rate_limit.as_ref().is_none_or(|r| r.status != next.status || r.window != next.window);
        let window = next.window.clone().unwrap_or_else(|| "usage".into()).replace('_', "-");
        let warning = match next.status.as_str() {
            "allowed_warning" if changed => Some(format!("Claude: the {window} limit is nearly used up")),
            "rejected" if changed => Some(format!("Claude: the {window} limit is reached")),
            _ => None,
        };
        self.rate_limit = Some(next);
        warning.map(|message| AdapterOutput::Event(AgentEvent::Warning { message })).into_iter().collect()
    }

    /// Why a turn that ended as failed failed.
    fn failure(&self, m: &Value, text: Option<&str>) -> ProviderFailure {
        let errors = m
            .get("errors")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; "))
            .filter(|e| !e.is_empty());
        // Prose (the result text, `errors`) is classified; codes (`terminal_reason`,
        // `subtype`) only name the failure when nothing else does.
        let prose = text.filter(|t| !t.trim().is_empty()).map(str::to_owned).or(errors);
        let status = m.get("api_error_status").and_then(Value::as_i64);
        let mut f = failure::from_text(prose.as_deref().unwrap_or_default(), status);
        if prose.is_none() {
            f.message = str_field(m, "terminal_reason")
                .or_else(|| str_field(m, "subtype"))
                .unwrap_or_else(|| "the turn failed".into());
        }
        if let Some(k) = self.turn_error.as_deref().and_then(kind_of_error) {
            f.kind = k;
        }
        if let Some(k) = m.get("api_error").and_then(Value::as_str).and_then(kind_of_api_error) {
            f.kind = k;
        }
        // A rejected unified limit is the account's limit, with its reset time.
        if let Some(r) = &self.rate_limit
            && r.status == "rejected"
            && matches!(f.kind, FailureKind::RateLimit | FailureKind::UsageLimit)
        {
            f.kind = FailureKind::UsageLimit;
            f.resets_at_ms = r.resets_at_ms;
        }
        f
    }

    fn assistant(&mut self, m: &Value) -> Vec<AdapterOutput> {
        self.turn_output = true;
        if let Some(e) = str_field(m, "error") {
            self.turn_error = Some(e);
        }
        let message = m.get("message").unwrap_or(&Value::Null);
        let message_id = str_field(message, "id");
        if let Some(id) = &message_id {
            self.diag.index_of(id);
            if m.get("parent_tool_use_id").is_some_and(|p| !p.is_null()) {
                self.diag.sidechain.insert(id.clone());
            }
        }
        if let (Some(id), Some(u)) = (&message_id, message.get("usage")) {
            let n = |k: &str| u.get(k).and_then(Value::as_u64);
            let (read, write) = (n("cache_read_input_tokens"), n("cache_creation_input_tokens"));
            let input = n("input_tokens").unwrap_or(0) + read.unwrap_or(0) + write.unwrap_or(0);
            self.turn_requests.insert(id.clone(), (input, read.unwrap_or(0), write));
        }
        let blocks = message.get("content").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut out = Vec::new();
        for block in &blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = block.get("text").and_then(Value::as_str).unwrap_or_default();
                    if text.trim().is_empty() {
                        continue;
                    }
                    let (text, truncated) = truncate(text, MAX_DURABLE_MESSAGE);
                    out.push(AdapterOutput::Event(AgentEvent::Message {
                        message_id: message_id.clone(),
                        text,
                        truncated,
                    }));
                }
                Some("tool_use") => {
                    let (Some(id), Some(name)) = (str_field(block, "id"), str_field(block, "name")) else {
                        continue;
                    };
                    self.tools.insert(id.clone(), name.clone());
                    let raw_input = block.get("input").unwrap_or(&Value::Null);
                    // Bash's command line; the CLI runs it in the session's cwd
                    // (journaled with `agent.started`), not a per-command one.
                    let command = (name == "Bash")
                        .then(|| raw_input.get("command").and_then(Value::as_str).map(str::to_owned))
                        .flatten();
                    let target = file_target(&name, raw_input)
                        .and_then(|(kind, path)| target_fingerprint(kind, &path, self.cwd.as_deref()));
                    let (input, input_truncated) = bound_json(raw_input, MAX_DURABLE_INPUT);
                    out.push(AdapterOutput::Event(AgentEvent::ToolStarted {
                        tool_use_id: id,
                        tool_name: name,
                        input,
                        input_truncated,
                        command: command.map(|c| truncate(&c, MAX_DURABLE_INPUT).0),
                        cwd: None,
                        request_id: message_id.clone(),
                        target,
                    }));
                }
                _ => {}
            }
        }
        out
    }

    fn user(&mut self, m: &Value) -> Vec<AdapterOutput> {
        let content = m.get("message").and_then(|msg| msg.get("content"));
        let Some(blocks) = content.and_then(Value::as_array) else { return Vec::new() };
        // Bash's structured result (`stdout`, `stderr`) sits beside the message;
        // it belongs to the tool result only when the message holds exactly one.
        let results =
            blocks.iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result")).count();
        let streams = m
            .get("tool_use_result")
            .filter(|r| results == 1 && r.get("stdout").is_some_and(Value::is_string))
            .map(|r| {
                let get = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
                (get("stdout"), get("stderr"))
            });
        let mut out = Vec::new();
        for block in blocks {
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let Some(tool_use_id) = str_field(block, "tool_use_id") else { continue };
            let is_error = block.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            let outcome = if self.rejected.remove(&tool_use_id) {
                ToolOutcome::Rejected
            } else if is_error {
                ToolOutcome::Failed
            } else {
                ToolOutcome::Succeeded
            };
            let tool_name = self.tools.remove(&tool_use_id);
            let (text, stderr) = match &streams {
                Some((stdout, stderr)) if tool_name.as_deref() == Some("Bash") && !is_error => {
                    (stdout.clone(), Some(stderr.clone()).filter(|s| !s.is_empty()))
                }
                _ => (tool_result_text(block.get("content").unwrap_or(&Value::Null)), None),
            };
            // A Bash command that ran and exited non-zero is an error result whose text
            // starts with "Exit code N" [verified 2.1.337]: the command ran, so it has
            // an exit code (a timeout or a tool error has none).
            let exit_code =
                if is_error && tool_name.as_deref() == Some("Bash") { bash_exit_code(&text) } else { None };
            let size = OutputSize::of(&[&text, stderr.as_deref().unwrap_or_default()]);
            let (output, mut output_truncated) = truncate_middle(&text, MAX_DURABLE_TEXT);
            let stderr = stderr.map(|s| {
                let (s, cut) = truncate_middle(&s, MAX_DURABLE_TEXT / 2);
                output_truncated |= cut;
                s
            });
            out.push(AdapterOutput::Event(AgentEvent::ToolFinished {
                tool_name,
                tool_use_id,
                outcome,
                output,
                output_truncated,
                exit_code,
                run_ms: None,
                stderr,
                size: Some(size),
            }));
        }
        out
    }

    /// One request's record: input side as the turn's `requests` counted it
    /// (so the two reconcile), else from `usage`; output from `usage` only.
    fn request_record(&mut self, id: &str, usage: Option<&Value>, duration_ms: Option<u64>) -> RequestRecord {
        self.diag.reported.insert(id.to_owned());
        let n = |k: &str| usage.and_then(|u| u.get(k)).and_then(Value::as_u64);
        let (input_tokens, cached_input_tokens, cache_write_tokens) = match self.turn_requests.get(id) {
            Some(&(input, read, write)) => (Some(input), Some(read), write),
            None => {
                let (i, r, w) =
                    (n("input_tokens"), n("cache_read_input_tokens"), n("cache_creation_input_tokens"));
                let input = i.map(|i| i + r.unwrap_or(0) + w.unwrap_or(0));
                (input, r, w)
            }
        };
        RequestRecord {
            index: self.diag.index_of(id),
            request_id: Some(id.to_owned()),
            input_tokens,
            cached_input_tokens,
            cache_write_tokens,
            output_tokens: n("output_tokens"),
            reasoning_tokens: None,
            duration_ms,
            sidechain: self.diag.sidechain.contains(id),
        }
    }

    /// Requests of the ending turn not yet reported (a sub-agent's, whose final
    /// usage is not streamed; one cut off by an interrupt): input side only.
    fn unreported_requests(&mut self) -> Vec<AdapterOutput> {
        let mut ids: Vec<(u32, String)> = self
            .turn_requests
            .keys()
            .filter(|id| !self.diag.reported.contains(*id))
            .map(|id| (self.diag.index.get(id).copied().unwrap_or(u32::MAX), id.clone()))
            .collect();
        ids.sort();
        let out = ids
            .into_iter()
            .map(|(_, id)| {
                AdapterOutput::Event(AgentEvent::RequestCompleted(Box::new(
                    self.request_record(&id, None, None),
                )))
            })
            .collect();
        self.diag = RequestDiag::default();
        out
    }

    fn result(&mut self, m: &Value) -> Vec<AdapterOutput> {
        let subtype = str_field(m, "subtype");
        let is_error = m.get("is_error").and_then(Value::as_bool).unwrap_or(true);
        let terminal = str_field(m, "terminal_reason");
        let interrupted = terminal.as_deref().is_some_and(|r| r.starts_with("aborted"));
        let result_text = str_field(m, "result").map(|t| truncate(&t, MAX_DURABLE_MESSAGE).0);
        // Seen with Claude Code 2.1.330: after resuming a session whose last turn
        // was interrupted, the CLI first emits a leftover `result` (success, no
        // text, no cost of its own) and only then works on the new message. It
        // is not the end of this turn: no output, no model use since `init`.
        let empty = result_text.as_deref().is_none_or(|t| t.trim().is_empty());
        if subtype.as_deref() == Some("success")
            && !is_error
            && empty
            && turn_cost(m).is_none()
            && !self.turn_output
        {
            return vec![AdapterOutput::Event(AgentEvent::Warning {
                message: "ignored a result with no output and no cost of its own (a leftover after a resume)"
                    .into(),
            })];
        }
        self.turn_output = false;
        let mut out = self.unreported_requests();
        let mut requests = None::<RequestStats>;
        for (input, read, write) in std::mem::take(&mut self.turn_requests).into_values() {
            requests.get_or_insert_with(RequestStats::default).add(input, read, write);
        }
        let success = subtype.as_deref() == Some("success") && !is_error;
        let failure = (!success && !interrupted).then(|| self.failure(m, result_text.as_deref()));
        self.turn_error = None;
        out.push(AdapterOutput::Event(AgentEvent::TurnFinished {
            success,
            interrupted,
            stop_reason: str_field(m, "stop_reason"),
            reason: terminal.or(subtype),
            duration_ms: m.get("duration_ms").and_then(Value::as_u64),
            cost_usd: m.get("total_cost_usd").and_then(Value::as_f64),
            turn_cost_usd: turn_cost(m),
            usage: turn_usage(m),
            requests: requests.map(Box::new),
            num_turns: m.get("num_turns").and_then(Value::as_u64),
            result_text,
            failure,
        }));
        out
    }

    fn control_request(&mut self, m: &Value) -> Vec<AdapterOutput> {
        let request = m.get("request").unwrap_or(&Value::Null);
        let Some(request_id) = str_field(m, "request_id") else { return Vec::new() };
        match request.get("subtype").and_then(Value::as_str) {
            Some("can_use_tool") => {
                let tool_use_id = str_field(request, "tool_use_id");
                self.pending_permissions.insert(request_id.clone(), tool_use_id.clone());
                let details = json!({
                    "display_name": request.get("display_name"),
                    "permission_suggestions": request.get("permission_suggestions"),
                    "blocked_path": request.get("blocked_path"),
                    "decision_reason": request.get("decision_reason"),
                });
                vec![AdapterOutput::PermissionRequested(PermissionRequest {
                    native_request_id: request_id,
                    tool_name: str_field(request, "tool_name").unwrap_or_else(|| "unknown".into()),
                    tool_use_id,
                    input: request.get("input").cloned().unwrap_or(Value::Null),
                    description: str_field(request, "description"),
                    details,
                })]
            }
            other => vec![AdapterOutput::Event(AgentEvent::Warning {
                message: format!("unsupported control request {other:?} (request {request_id})"),
            })],
        }
    }

    fn control_response(&mut self, m: &Value) -> Vec<AdapterOutput> {
        let response = m.get("response").unwrap_or(&Value::Null);
        let id = str_field(response, "request_id").unwrap_or_default();
        if self.interrupt_ids.remove(&id) {
            return vec![AdapterOutput::Event(AgentEvent::InterruptAcknowledged)];
        }
        if response.get("subtype").and_then(Value::as_str) == Some("error") {
            return vec![AdapterOutput::Event(AgentEvent::Warning {
                message: format!(
                    "control request {id} failed: {}",
                    str_field(response, "error").unwrap_or_default()
                ),
            })];
        }
        Vec::new()
    }

    fn control_cancel(&mut self, m: &Value) -> Vec<AdapterOutput> {
        let Some(id) = str_field(m, "request_id") else { return Vec::new() };
        if !self.pending_permissions.contains_key(&id) {
            return Vec::new();
        }
        self.mark_rejected(&id);
        vec![AdapterOutput::PermissionCancelled { native_request_id: id }]
    }

    // --- outbound -----------------------------------------------------------

    /// A user turn.
    pub fn encode_user_message(&self, text: &str) -> Value {
        json!({
            "type": "user",
            "message": {"role": "user", "content": text},
            "parent_tool_use_id": null,
            "session_id": self.native_session_id.as_deref().unwrap_or(""),
        })
    }

    /// The answer to a `can_use_tool` request. Allow passes the original
    /// input unchanged (`updatedInput` is required by the CLI).
    pub fn encode_permission(
        &mut self,
        native_request_id: &str,
        decision: &PermissionDecision,
        original_input: &Value,
    ) -> Value {
        let response = match decision {
            PermissionDecision::Allow => {
                self.pending_permissions.remove(native_request_id);
                json!({"behavior": "allow", "updatedInput": original_input})
            }
            PermissionDecision::Deny { message } => {
                self.mark_rejected(native_request_id);
                json!({"behavior": "deny", "message": message})
            }
        };
        json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": native_request_id, "response": response},
        })
    }

    pub fn encode_interrupt(&mut self) -> Value {
        self.next_control_id += 1;
        let id = format!("switchyard-interrupt-{}", self.next_control_id);
        self.interrupt_ids.insert(id.clone());
        json!({"type": "control_request", "request_id": id, "request": {"subtype": "interrupt"}})
    }
}

/// The exit code of a Bash error result: its first line is `Exit code N`.
/// The single file a tool call reads or writes, for its fingerprint (ADR 0061):
/// Claude's file tools by their path field, and a Bash command only when it is
/// one plain read of one file ([`plain_file_read`]). Searches and other commands
/// have none: their arguments are not a target.
fn file_target(tool: &str, input: &Value) -> Option<(&'static str, String)> {
    let field = |k: &str| input.get(k).and_then(Value::as_str).map(str::to_owned);
    match tool {
        "Read" => Some(("read", field("file_path")?)),
        "Write" | "Edit" | "MultiEdit" => Some(("write", field("file_path")?)),
        "NotebookEdit" => Some(("write", field("notebook_path")?)),
        "Bash" => Some(("read", plain_file_read(&field("command")?)?)),
        _ => None,
    }
}

/// The file of a command that only prints one file (`cat`, `head`, `tail`,
/// `sed`, `nl`, `wc`, `less`, `more`): one simple command, no shell syntax, no
/// quoting except around a `sed` script, exactly one file operand. `None` otherwise.
pub(crate) fn plain_file_read(command: &str) -> Option<String> {
    if command.chars().any(|c| "|;&<>$`(){}\"*?\n\\".contains(c)) {
        return None;
    }
    let mut tokens = command.split_whitespace();
    let program = tokens.next()?.rsplit('/').next()?;
    if !["cat", "head", "tail", "sed", "nl", "wc", "less", "more"].contains(&program) {
        return None;
    }
    let (mut operands, mut script_given) = (Vec::new(), false);
    let mut takes_value = false;
    for raw in tokens {
        if takes_value {
            takes_value = false;
            continue;
        }
        let quoted = raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'');
        let t = if quoted { &raw[1..raw.len() - 1] } else { raw };
        if t.contains('\'') {
            return None;
        }
        if !quoted && t.starts_with('-') && t.len() > 1 {
            takes_value = matches!((program, t), ("head" | "tail", "-n" | "-c") | ("sed", "-e"));
            script_given |= program == "sed" && t == "-e";
            continue;
        }
        if program == "sed" && !script_given {
            script_given = true;
            continue;
        }
        if quoted {
            return None;
        }
        operands.push(t);
    }
    match operands.as_slice() {
        [path] => Some((*path).to_owned()),
        _ => None,
    }
}

fn bash_exit_code(text: &str) -> Option<i64> {
    let first = text.lines().next()?.trim();
    first.strip_prefix("Exit code ")?.trim().parse().ok()
}

fn tool_result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => {
            parts.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n")
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Cost of one turn: the sum of `costUSD` over `model_usage_since_last_result`
/// (one entry per model used since the previous `result`). `total_cost_usd` is the
/// session's running total instead. `None` when the CLI reports no usage for the
/// turn (an aborted turn reports `{}`).
fn turn_cost(m: &Value) -> Option<f64> {
    let models = m.get("model_usage_since_last_result")?.as_object()?;
    let costs: Vec<f64> = models.values().filter_map(|u| u.get("costUSD").and_then(Value::as_f64)).collect();
    if costs.is_empty() { None } else { Some(costs.iter().sum()) }
}

/// Tokens of one turn, from the same per-model counts as [`turn_cost`]
/// (verified 2.1.322: they equal the result's `usage` for a single-model turn).
/// Input counts every prompt token, cache reads and writes included; the cached
/// part is the cache reads. `None` when the CLI reports no usage for the turn.
fn turn_usage(m: &Value) -> Option<crate::event::TokenUsage> {
    let models = m.get("model_usage_since_last_result")?.as_object()?;
    if models.is_empty() {
        return None;
    }
    let n = |u: &Value, k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    // Reported means the key is there, for at least one model.
    let sum = |k: &str| models.values().filter_map(|u| u.get(k).and_then(Value::as_u64)).reduce(|a, b| a + b);
    let mut t = crate::event::TokenUsage::default();
    for u in models.values() {
        t.input_tokens +=
            n(u, "inputTokens") + n(u, "cacheReadInputTokens") + n(u, "cacheCreationInputTokens");
        t.cached_input_tokens += n(u, "cacheReadInputTokens");
        t.output_tokens += n(u, "outputTokens");
        t.reasoning_output_tokens += n(u, "thinkingTokens");
    }
    // Claude's thinking tokens are part of `outputTokens` (fixtures: always
    // fewer than the output); the total does not add them again.
    t.cache_write_tokens = sum("cacheCreationInputTokens");
    t.reasoning_tokens = sum("thinkingTokens");
    t.total_tokens = t.input_tokens + t.output_tokens;
    Some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bash_command_that_exits_non_zero_has_its_exit_code() {
        let mut n = Normalizer::new();
        n.ingest(br#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"b1","name":"Bash","input":{"command":"sh -c 'exit 3'"}},{"type":"tool_use","id":"b2","name":"Bash","input":{"command":"sleep 999"}},{"type":"tool_use","id":"r1","name":"Read","input":{"file_path":"/x"}}]}}"#);
        // Recorded from 2.1.337: a command that ran and exited 3.
        let ran = n.ingest(br#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"Exit code 3\nout\nerr","is_error":true,"tool_use_id":"b1"}]},"tool_use_result":"Error: Exit code 3\nout\nerr"}"#);
        let other = n.ingest(br#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"Command timed out after 2m","is_error":true,"tool_use_id":"b2"},{"type":"tool_result","content":"Exit code 1","is_error":true,"tool_use_id":"r1"}]}}"#);
        let codes: Vec<(String, Option<i64>)> = ran
            .iter()
            .chain(other.iter())
            .filter_map(|o| match o {
                AdapterOutput::Event(AgentEvent::ToolFinished {
                    tool_use_id, exit_code, outcome, ..
                }) => {
                    assert_eq!(*outcome, ToolOutcome::Failed);
                    Some((tool_use_id.clone(), *exit_code))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            codes,
            vec![("b1".into(), Some(3)), ("b2".into(), None), ("r1".into(), None)],
            "only a Bash command that ran has an exit code"
        );
    }

    #[test]
    fn turn_usage_counts_every_prompt_token_and_the_cached_part() {
        let out = replay("write_allow").1;
        let usages: Vec<_> = events(&out)
            .into_iter()
            .filter_map(|e| match e {
                AgentEvent::TurnFinished { usage, .. } => Some(*usage),
                _ => None,
            })
            .collect();
        let u = usages[0].unwrap();
        assert_eq!(
            (u.input_tokens, u.cached_input_tokens, u.output_tokens),
            (6 + 48_299 + 6_342, 48_299, 561)
        );
        assert_eq!((u.reasoning_output_tokens, u.total_tokens), (220, 6 + 48_299 + 6_342 + 561));
        // An aborted turn reports no usage: unknown, not zero.
        let interrupted = replay("interrupt").1;
        assert!(
            events(&interrupted)
                .into_iter()
                .any(|e| matches!(e, AgentEvent::TurnFinished { usage: None, .. }))
        );
    }

    /// ADR 0058: cache writes and reasoning are their own categories, and the
    /// per-request counts add up to the CLI's own `modelUsage` for the turn.
    #[test]
    fn turn_usage_keeps_cache_writes_reasoning_and_requests_apart() {
        let out = replay("write_allow").1;
        let turns: Vec<_> = events(&out)
            .into_iter()
            .filter_map(|e| match e {
                AgentEvent::TurnFinished { usage, requests, .. } => {
                    Some((*usage, requests.as_deref().copied()))
                }
                _ => None,
            })
            .collect();
        let (u, r) = (turns[0].0.unwrap(), turns[0].1.unwrap());
        assert_eq!((u.cache_write_tokens, u.reasoning_tokens), (Some(6_342), Some(220)));
        assert!(u.reasoning_tokens.unwrap() <= u.output_tokens, "thinking is part of output, not added");
        assert_eq!(r.requests, 3);
        assert_eq!(
            (r.input_tokens, r.cached_input_tokens, r.cache_write_tokens),
            (u.input_tokens, u.cached_input_tokens, u.cache_write_tokens),
            "the requests' input side sums to modelUsage"
        );
        assert_eq!(r.max_context_tokens, 2 + 18_779 + 379, "the largest single request");
        let r2 = turns[1].1.unwrap();
        assert_eq!((r2.requests, r2.input_tokens, r2.cache_write_tokens), (1, 2 + 19_158 + 97, Some(97)));
        assert_eq!(turns[1].0.unwrap().input_tokens, r2.input_tokens, "the second turn's own share");
        // An aborted turn has no usage, but its request was observed.
        let interrupted = replay("interrupt").1;
        let first = events(&interrupted)
            .into_iter()
            .find_map(|e| match e {
                AgentEvent::TurnFinished { usage, requests, .. } => {
                    Some((*usage, requests.as_deref().copied()))
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(first.0, None);
        let r = first.1.unwrap();
        assert_eq!((r.requests, r.input_tokens, r.cache_write_tokens), (1, 2 + 12_816 + 3_856, Some(3_856)));
    }

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/claude-2.1.322");

    fn replay(name: &str) -> (Normalizer, Vec<AdapterOutput>) {
        let text = std::fs::read_to_string(format!("{FIXTURES}/{name}.stdout.jsonl")).unwrap();
        let mut n = Normalizer::new();
        let mut out = Vec::new();
        for line in text.lines() {
            out.extend(n.ingest(line.as_bytes()));
        }
        (n, out)
    }

    fn events(out: &[AdapterOutput]) -> Vec<&AgentEvent> {
        out.iter().filter_map(|o| if let AdapterOutput::Event(e) = o { Some(e) } else { None }).collect()
    }

    #[test]
    fn write_allow_transcript() {
        let (n, out) = replay("write_allow");
        let ev = events(&out);
        assert!(matches!(ev[0], AgentEvent::Ready { .. }));
        assert_eq!(
            ev.iter().filter(|e| matches!(e, AgentEvent::Ready { .. })).count(),
            1,
            "init per turn reported once"
        );
        assert!(n.native_session_id().is_some());
        let perms: Vec<_> =
            out.iter().filter(|o| matches!(o, AdapterOutput::PermissionRequested(_))).collect();
        assert_eq!(perms.len(), 1);
        let AdapterOutput::PermissionRequested(p) = perms[0] else { unreachable!() };
        assert_eq!(p.tool_name, "Write");
        assert!(p.tool_use_id.as_deref().is_some_and(|id| id.starts_with("toolu_")));
        assert_eq!(p.input["content"], "switchyard");
        assert!(
            ev.iter().any(|e| matches!(e, AgentEvent::ToolStarted { tool_name, .. } if tool_name == "Write"))
        );
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::ToolFinished { outcome: ToolOutcome::Succeeded, tool_name: Some(t), .. } if t == "Write")));
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::Message { text, .. } if text.starts_with("DONE"))));
        let turns: Vec<_> =
            ev.iter().filter(|e| matches!(e, AgentEvent::TurnFinished { success: true, .. })).collect();
        assert_eq!(turns.len(), 2);
        let live_text: String = out
            .iter()
            .filter_map(|o| match o {
                AdapterOutput::Live(c) if c.kind == LiveKind::Text => Some(c.text.as_str()),
                _ => None,
            })
            .collect();
        assert!(live_text.contains("DONE") && live_text.contains("SECOND"));
    }

    #[test]
    fn denied_tool_is_reported_as_rejected() {
        let text = std::fs::read_to_string(format!("{FIXTURES}/write_deny.stdout.jsonl")).unwrap();
        let mut n = Normalizer::new();
        let mut finished = Vec::new();
        for line in text.lines() {
            for o in n.ingest(line.as_bytes()) {
                if let AdapterOutput::PermissionRequested(p) = &o {
                    let msg = n.encode_permission(
                        &p.native_request_id,
                        &PermissionDecision::Deny { message: "no".into() },
                        &p.input,
                    );
                    assert_eq!(msg["response"]["response"]["behavior"], "deny");
                }
                if let AdapterOutput::Event(e @ AgentEvent::ToolFinished { .. }) = o {
                    finished.push(e);
                }
            }
        }
        assert!(matches!(&finished[..], [AgentEvent::ToolFinished { outcome: ToolOutcome::Rejected, .. }]));
    }

    fn turn_costs(out: &[AdapterOutput]) -> Vec<(Option<f64>, Option<f64>)> {
        events(out)
            .into_iter()
            .filter_map(|e| match e {
                AgentEvent::TurnFinished { cost_usd, turn_cost_usd, .. } => Some((*cost_usd, *turn_cost_usd)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn turn_cost_is_per_turn_and_cost_usd_is_the_session_total() {
        let close = |a: Option<f64>, b: f64| a.is_some_and(|a| (a - b).abs() < 1e-9);
        // Two turns in one process: the total grows, each turn reports its own cost.
        let two = turn_costs(&replay("write_allow").1);
        assert_eq!(two.len(), 2);
        assert!(close(two[0].0, 0.00203249) && close(two[0].1, 0.00203249));
        assert!(close(two[1].0, 0.00224667) && close(two[1].1, 0.00021418));
        // A resumed process carries the earlier total; the turn itself is small.
        let resumed = turn_costs(&replay("resume").1);
        assert!(close(resumed[0].0, 0.00453177) && close(resumed[0].1, 0.00028583));
        // An aborted turn reports no usage: unknown, not zero.
        let interrupted = turn_costs(&replay("interrupt").1);
        assert_eq!(interrupted[0].1, None);
    }

    #[test]
    fn a_leftover_result_after_a_resume_does_not_end_the_turn() {
        let mut n = Normalizer::new();
        let init =
            br#"{"type":"system","subtype":"init","session_id":"s1","tools":[],"model":"m","cwd":"/w"}"#;
        n.ingest(init);
        // Success, no text, no model use since the last result, nothing produced yet.
        let leftover = br#"{"type":"result","subtype":"success","is_error":false,"result":"","duration_ms":176,"total_cost_usd":4.4,"model_usage_since_last_result":{}}"#;
        let out = n.ingest(leftover);
        assert!(matches!(&out[..], [AdapterOutput::Event(AgentEvent::Warning { .. })]), "{out:?}");
        // The real turn follows and ends normally.
        n.ingest(br#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"done"}]}}"#);
        let real = br#"{"type":"result","subtype":"success","is_error":false,"result":"done","total_cost_usd":4.5,"model_usage_since_last_result":{"m":{"costUSD":0.1}}}"#;
        assert!(matches!(
            &n.ingest(real)[..],
            [AdapterOutput::Event(AgentEvent::TurnFinished { success: true, .. })]
        ));
        // An interrupted turn still ends, output or not.
        n.ingest(init);
        let aborted = br#"{"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_tools"}"#;
        assert!(matches!(
            &n.ingest(aborted)[..],
            [AdapterOutput::Event(AgentEvent::TurnFinished { interrupted: true, .. })]
        ));
    }

    #[test]
    fn interrupt_transcript_reports_interrupted_turn() {
        let (_, out) = replay("interrupt");
        let ev = events(&out);
        assert!(
            ev.iter()
                .any(|e| matches!(e, AgentEvent::TurnFinished { interrupted: true, success: false, .. }))
        );
        assert!(
            ev.iter()
                .any(|e| matches!(e, AgentEvent::TurnFinished { success: true, interrupted: false, .. }))
        );
    }

    #[test]
    fn cancelled_permission_is_reported_and_tool_rejected() {
        let (_, out) = replay("interrupt_pending_permission");
        let requested = out
            .iter()
            .find_map(|o| match o {
                AdapterOutput::PermissionRequested(p) => Some(p.native_request_id.clone()),
                _ => None,
            })
            .unwrap();
        assert!(out.iter().any(|o| matches!(o, AdapterOutput::PermissionCancelled { native_request_id } if *native_request_id == requested)));
        let ev = events(&out);
        assert!(
            ev.iter().any(|e| matches!(e, AgentEvent::ToolFinished { outcome: ToolOutcome::Rejected, .. }))
        );
        assert!(ev.iter().any(|e| matches!(e, AgentEvent::TurnFinished { interrupted: true, reason: Some(r), .. } if r == "aborted_tools")));
    }

    #[test]
    fn parallel_bash_requests_and_resume_identity() {
        let (_, out) = replay("bash_ask");
        let perms: Vec<_> = out
            .iter()
            .filter_map(|o| match o {
                AdapterOutput::PermissionRequested(p) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(perms.len(), 2);
        assert!(perms.iter().all(|p| p.tool_name == "Bash"));
        // The resume transcript was recorded with `--resume 79affdf0-…` (see
        // the fixture README): the CLI keeps reporting that same id.
        let (n, out) = replay("resume");
        assert_eq!(n.native_session_id(), Some("79affdf0-a2dd-4729-8a50-88aef6a07705"));
        assert!(
            events(&out).iter().any(|e| matches!(e, AgentEvent::Message { text, .. } if text == "notes.txt"))
        );
    }

    #[test]
    fn queued_message_transcript_has_two_turns() {
        let (_, out) = replay("queued_message");
        let turns = events(&out).into_iter().filter(|e| matches!(e, AgentEvent::TurnFinished { .. })).count();
        assert_eq!(turns, 2);
    }

    #[test]
    fn malformed_and_unknown_lines_are_safe() {
        let mut n = Normalizer::new();
        assert!(matches!(&n.ingest(b"{not json")[..], [AdapterOutput::Event(AgentEvent::Warning { .. })]));
        assert!(matches!(&n.ingest(b"[1,2]")[..], [AdapterOutput::Event(AgentEvent::Warning { .. })]));
        assert!(n.ingest(br#"{"type":"brand_new_type","x":1}"#).is_empty());
        assert!(n.ingest(br#"{"type":"assistant"}"#).is_empty());
        assert!(n.ingest(br#"{"type":"control_request","request":{"subtype":"can_use_tool"}}"#).is_empty());
    }

    #[test]
    fn outbound_encodings() {
        let mut n = Normalizer::new();
        let user = n.encode_user_message("hi");
        assert_eq!(user["message"]["content"], "hi");
        let allow = n.encode_permission("r1", &PermissionDecision::Allow, &json!({"a": 1}));
        assert_eq!(allow["response"]["response"], json!({"behavior": "allow", "updatedInput": {"a": 1}}));
        let int = n.encode_interrupt();
        let id = int["request_id"].as_str().unwrap().to_owned();
        let ack = n.ingest(json!({"type":"control_response","response":{"subtype":"success","request_id": id,"response":{}}}).to_string().as_bytes());
        assert_eq!(ack, vec![AdapterOutput::Event(AgentEvent::InterruptAcknowledged)]);
    }

    fn failure_of(out: &[AdapterOutput]) -> Option<ProviderFailure> {
        events(out).into_iter().find_map(|e| match e {
            AgentEvent::TurnFinished { failure, .. } => failure.clone(),
            _ => None,
        })
    }

    #[test]
    fn a_rejected_unified_limit_fails_the_turn_with_its_reset_time() {
        let mut n = Normalizer::new();
        n.ingest(
            br#"{"type":"system","subtype":"init","session_id":"s1","tools":[],"model":"m","cwd":"/w"}"#,
        );
        let warn = n.ingest(br#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","resetsAt":1764500000,"rateLimitType":"five_hour","utilization":0.91},"uuid":"u","session_id":"s1"}"#);
        assert!(
            matches!(&events(&warn)[..], [AgentEvent::Warning { message }] if message.contains("five-hour limit is nearly"))
        );
        // The same status again says nothing new.
        assert!(n.ingest(br#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","resetsAt":1764500000,"rateLimitType":"five_hour"},"uuid":"u","session_id":"s1"}"#).is_empty());
        let reject = n.ingest(br#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1764500000,"rateLimitType":"five_hour"},"uuid":"u","session_id":"s1"}"#);
        assert_eq!(events(&reject).len(), 1);
        n.ingest(br#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"You've hit your limit \u00b7 resets 3pm"}]},"parent_tool_use_id":null,"error":"rate_limit","session_id":"s1","uuid":"a"}"#);
        let out = n.ingest(br#"{"type":"result","subtype":"success","is_error":true,"result":"You've hit your limit \u00b7 resets 3pm","api_error_status":429,"duration_ms":5,"num_turns":1,"total_cost_usd":0}"#);
        let f = failure_of(&out).unwrap();
        assert_eq!(f.kind, FailureKind::UsageLimit);
        assert_eq!(f.resets_at_ms, Some(1_764_500_000_000));
        assert!(f.message.contains("hit your limit"));
    }

    #[test]
    fn typed_errors_classify_a_failed_turn() {
        let mut n = Normalizer::new();
        n.ingest(
            br#"{"type":"system","subtype":"init","session_id":"s1","tools":[],"model":"m","cwd":"/w"}"#,
        );
        n.ingest(br#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"Invalid API key"}]},"parent_tool_use_id":null,"error":"authentication_failed","session_id":"s1","uuid":"a"}"#);
        let out = n.ingest(br#"{"type":"result","subtype":"success","is_error":true,"result":"Invalid API key","api_error_status":401}"#);
        assert_eq!(failure_of(&out).unwrap().kind, FailureKind::Auth);
        // The next turn starts clean: an untyped overload is read from its status.
        n.ingest(
            br#"{"type":"system","subtype":"init","session_id":"s1","tools":[],"model":"m","cwd":"/w"}"#,
        );
        n.ingest(br#"{"type":"assistant","message":{"id":"m2","content":[{"type":"text","text":"working"}]},"parent_tool_use_id":null,"session_id":"s1","uuid":"b"}"#);
        let out = n.ingest(br#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["API Error: 529"],"api_error_status":529}"#);
        let f = failure_of(&out).unwrap();
        assert_eq!((f.kind, f.message.as_str()), (FailureKind::Overloaded, "API Error: 529"));
        // A successful turn carries no failure.
        let ok = n.ingest(br#"{"type":"result","subtype":"success","is_error":false,"result":"done","total_cost_usd":1.0,"model_usage_since_last_result":{"m":{"costUSD":0.1}}}"#);
        assert_eq!(failure_of(&ok), None);
    }

    // --- ADR 0061: per-request records, tool sizes and targets, compactions ---

    /// Each turn's request records, in order, with the turn they belong to.
    fn turns_with_requests(out: &[AdapterOutput]) -> Vec<(Vec<RequestRecord>, AgentEvent)> {
        let mut turns = Vec::new();
        let mut current = Vec::new();
        for e in events(out) {
            match e {
                AgentEvent::RequestCompleted(r) => current.push((**r).clone()),
                t @ AgentEvent::TurnFinished { .. } => turns.push((std::mem::take(&mut current), t.clone())),
                _ => {}
            }
        }
        assert!(current.is_empty(), "every request record precedes its turn's completion");
        turns
    }

    #[test]
    fn request_records_reconcile_with_the_turn() {
        // Recorded 2.1.322: a turn of three requests, then a turn of one.
        let (_, out) = replay("write_allow");
        let turns = turns_with_requests(&out);
        assert_eq!(turns.len(), 2);
        for (records, turn) in &turns {
            let AgentEvent::TurnFinished { usage: Some(u), requests: Some(stats), .. } = turn else {
                panic!("turn without usage: {turn:?}")
            };
            let idx: Vec<u32> = records.iter().map(|r| r.index).collect();
            assert_eq!(idx, (1..=stats.requests).collect::<Vec<_>>(), "one record per request, 1-based");
            let sum =
                |f: fn(&RequestRecord) -> Option<u64>| records.iter().map(|r| f(r).unwrap()).sum::<u64>();
            assert_eq!(sum(|r| r.input_tokens), stats.input_tokens);
            assert_eq!(sum(|r| r.cached_input_tokens), stats.cached_input_tokens);
            assert_eq!(Some(sum(|r| r.cache_write_tokens)), stats.cache_write_tokens);
            assert_eq!(
                records.iter().map(|r| r.input_tokens.unwrap()).max().unwrap(),
                stats.max_context_tokens
            );
            // Output: each request's final count (message_delta) adds up to the turn's.
            assert_eq!(sum(|r| r.output_tokens), u.output_tokens);
            assert_eq!(sum(|r| r.input_tokens), u.input_tokens);
            for r in records {
                assert!(r.request_id.as_deref().is_some_and(|id| id.starts_with("msg_")));
                assert!(r.duration_ms.is_some(), "streamed requests are timed");
                assert_eq!(r.reasoning_tokens, None, "Claude reports no per-request reasoning count");
                assert!(!r.sidechain);
            }
        }
        assert_eq!(
            turns[0].0.iter().map(|r| r.output_tokens.unwrap()).collect::<Vec<_>>(),
            vec![263, 241, 57]
        );
    }

    #[test]
    fn a_tool_call_names_its_request_and_its_result_comes_before_the_next_one() {
        let (_, out) = replay("write_allow");
        let ev = events(&out);
        let mut checked = 0;
        for (i, e) in ev.iter().enumerate() {
            let AgentEvent::ToolStarted { tool_use_id, request_id: Some(rid), .. } = e else { continue };
            // The issuing request's record follows the call (its final usage comes last).
            let issued = ev[i..].iter().position(|e| {
                matches!(e, AgentEvent::RequestCompleted(r) if r.request_id.as_deref() == Some(rid.as_str()))
            });
            let result = ev.iter().position(
                |e| matches!(e, AgentEvent::ToolFinished { tool_use_id: t, .. } if t == tool_use_id),
            );
            let (Some(issued), Some(result)) = (issued, result) else {
                panic!("unmatched tool {tool_use_id}")
            };
            let next = ev[result..].iter().position(|e| matches!(e, AgentEvent::RequestCompleted(_)));
            assert!(i + issued < result, "the issuing request ends before the result");
            assert!(next.is_some(), "a later request reads the result");
            checked += 1;
        }
        assert!(checked >= 2);
    }

    #[test]
    fn requests_without_final_usage_are_reported_at_the_turn_end_input_side_only() {
        let mut n = Normalizer::new();
        // A sub-agent's request: an assistant line only (its stream is not sent).
        n.ingest(br#"{"type":"assistant","parent_tool_use_id":"t1","message":{"id":"msg_sub","content":[],"usage":{"input_tokens":5,"cache_read_input_tokens":100,"cache_creation_input_tokens":20,"output_tokens":3}}}"#);
        // A main-thread request cut off before its message_delta.
        n.ingest(br#"{"type":"stream_event","event":{"type":"message_start","message":{"id":"msg_cut","usage":{"input_tokens":1}}}}"#);
        n.ingest(br#"{"type":"assistant","message":{"id":"msg_cut","content":[],"usage":{"input_tokens":1,"output_tokens":1}}}"#);
        let out = n.ingest(br#"{"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_streaming"}"#);
        let turns = turns_with_requests(&out);
        let records = &turns[0].0;
        assert_eq!(records.len(), 2);
        assert_eq!((records[0].index, records[0].request_id.as_deref()), (1, Some("msg_sub")));
        assert!(records[0].sidechain);
        assert_eq!(records[0].input_tokens, Some(125));
        assert_eq!(records[0].cache_write_tokens, Some(20));
        assert_eq!(
            (records[1].index, records[1].cache_write_tokens),
            (2, None),
            "unreported stays unreported"
        );
        for r in records {
            assert_eq!(
                (r.output_tokens, r.duration_ms),
                (None, None),
                "no final usage, no timing: none invented"
            );
        }
        // The next turn numbers its requests from 1 again.
        n.ingest(br#"{"type":"stream_event","event":{"type":"message_start","message":{"id":"msg_next"}}}"#);
        let next = n.ingest(br#"{"type":"stream_event","event":{"type":"message_delta","usage":{"input_tokens":2,"output_tokens":9}}}"#);
        let AgentEvent::RequestCompleted(r) = events(&next)[0] else { panic!() };
        assert_eq!((r.index, r.input_tokens, r.output_tokens), (1, Some(2), Some(9)));
    }

    #[test]
    fn compactions_carry_only_what_the_cli_reported() {
        let mut n = Normalizer::new();
        n.ingest(br#"{"type":"system","subtype":"status","status":"compacting"}"#);
        let full = n.ingest(br#"{"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"auto","pre_tokens":201000,"post_tokens":38000}}"#);
        let bare = n.ingest(br#"{"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"manual","pre_tokens":5000}}"#);
        let none = n.ingest(br#"{"type":"system","subtype":"compact_boundary"}"#);
        match (events(&full)[0], events(&bare)[0], events(&none)[0]) {
            (
                AgentEvent::Compacted {
                    trigger: t1,
                    pre_tokens: Some(201_000),
                    post_tokens: Some(38_000),
                    duration_ms: Some(_),
                },
                AgentEvent::Compacted {
                    trigger: t2,
                    pre_tokens: Some(5000),
                    post_tokens: None,
                    duration_ms: None,
                },
                AgentEvent::Compacted {
                    trigger: None,
                    pre_tokens: None,
                    post_tokens: None,
                    duration_ms: None,
                },
            ) => assert_eq!((t1.as_deref(), t2.as_deref()), (Some("auto"), Some("manual"))),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn tool_results_are_measured_before_truncation() {
        let mut n = Normalizer::new();
        n.ingest(br#"{"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"r1","name":"Read","input":{"file_path":"/x"}}]}}"#);
        let big = "line\n".repeat(5000);
        let line = json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"r1","content":big}]}});
        let out = n.ingest(line.to_string().as_bytes());
        let AgentEvent::ToolFinished { output, output_truncated, size: Some(size), .. } = events(&out)[0]
        else {
            panic!()
        };
        assert!(*output_truncated && output.len() <= MAX_DURABLE_TEXT + 200);
        assert_eq!((size.bytes, size.lines), (25_000, 5000));
        // Bash: stdout and stderr together.
        n.ingest(br#"{"type":"assistant","message":{"id":"m2","content":[{"type":"tool_use","id":"b1","name":"Bash","input":{"command":"make"}}]}}"#);
        let out = n.ingest(br#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"b1","content":"ok"}]},"tool_use_result":{"stdout":"a\nb\n","stderr":"w"}}"#);
        let AgentEvent::ToolFinished { size: Some(size), .. } = events(&out)[0] else { panic!() };
        assert_eq!((size.bytes, size.lines), (5, 3));
    }

    #[test]
    fn file_targets_group_the_same_file_across_worktrees_and_ignore_other_arguments() {
        let start = |n: &mut Normalizer, id: &str, name: &str, input: Value| {
            let line = json!({"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","id":id,"name":name,"input":input}]}});
            match events(&n.ingest(line.to_string().as_bytes()))[0] {
                AgentEvent::ToolStarted { target, .. } => target.clone(),
                other => panic!("{other:?}"),
            }
        };
        let mut a = Normalizer::new();
        a.ingest(br#"{"type":"system","subtype":"init","session_id":"s1","cwd":"/data/ws/one"}"#);
        let mut b = Normalizer::new();
        b.ingest(br#"{"type":"system","subtype":"init","session_id":"s2","cwd":"/data/ws/two"}"#);
        let read_a =
            start(&mut a, "1", "Read", json!({"file_path": "/data/ws/one/src/lib.rs", "offset": 10}));
        let read_b = start(&mut b, "2", "Read", json!({"file_path": "/data/ws/two/./src/lib.rs"}));
        let cat_b = start(&mut b, "3", "Bash", json!({"command": "sed -n '1,200p' src/lib.rs"}));
        let edit_a = start(&mut a, "4", "Edit", json!({"file_path": "/data/ws/one/src/lib.rs"}));
        assert!(read_a.is_some());
        assert_eq!(read_a, read_b, "same file in two worktrees");
        assert_eq!(read_a, cat_b, "a plain shell read is the same target");
        assert_ne!(read_a, edit_a, "a write is another kind of target");
        let fp = read_a.unwrap();
        assert!(fp.len() == 16 && fp.chars().all(|c| c.is_ascii_hexdigit()) && !fp.contains("lib"));
        for command in [
            "cat src/a.rs | grep x",
            "grep -rn TOKEN src",
            "curl -H 'Authorization: x' https://e",
            "cat a.rs b.rs",
            "cat $HOME/.env",
            "head -n 5",
            "export K=v; cat a",
            "rg pattern src/lib.rs",
        ] {
            assert_eq!(start(&mut a, "x", "Bash", json!({"command": command})), None, "{command}");
        }
        for t in ["Grep", "Glob", "WebFetch"] {
            assert_eq!(
                start(&mut a, "y", t, json!({"pattern": "p", "path": "/data/ws/one/src"})),
                None,
                "{t}"
            );
        }
        assert_eq!(plain_file_read("head -n 40 src/main.rs").as_deref(), Some("src/main.rs"));
        assert_eq!(plain_file_read("sed -e 's/a/b/' -n f.txt").as_deref(), Some("f.txt"));
        assert_eq!(plain_file_read("/bin/cat -n 'q.txt'"), None, "a quoted file operand is not parsed");
    }
}
