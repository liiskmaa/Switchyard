# ADR 0061: Token diagnostics per request, tool result and compaction

- Status: accepted for review (2026-12-07). Measurement only: changes no accounting, decision or behaviour.
- Builds on ADR 0051 (command ledger), ADR 0053 (usage attribution), ADR 0058 (per-turn `requests`).

## Context

The observability audit of 2026-12-07 found that the journal attributes tokens exactly per turn, but cannot say what
happens inside a turn:
- which request grew the context;
- which tool result or read it carried;
- whether the CLI compacted.

That needed the native transcripts: provider-specific, full of content, and deleted by Claude after 30 days. The
adapters already parse per-request usage, then fold it into one total per turn.

## Decision

Diagnostic records, journaled through the existing event architecture. There is no new table and no migration: the
events table is already indexed by session, task and type.

### `diagnostic.request`
One model request: `{index, request_id?, input_tokens?, cached_input_tokens?, cache_write_tokens?, output_tokens?,
reasoning_tokens?, duration_ms?, sidechain?}`. It is journaled before its turn's `agent.turn_completed`.

**Claude:**
- Input side from the message's usage, the same figures that build `requests`, so the two reconcile by construction.
- Output from the stream's `message_delta`. Verified 2.1.322: the requests' outputs sum to the turn's output, 263 + 241
  + 57 = 561.
- Duration as the adapter observed it, from `status: requesting` to `message_delta`.
- A request with no `message_delta` is reported at the turn's end with its input side only: a sub-agent's request (its
  stream is not sent), or one cut off by an interrupt.

**Codex:** each `thread/tokenUsage/updated.last`. Codex names no request id and reports no timing.

**Gemini:** none. ACP reports usage per prompt only.

### `diagnostic.compaction`
`{trigger?, pre_tokens?, post_tokens?, duration_ms?}`.
- **Claude:** `compact_boundary.compact_metadata`, read from the 2.1.337 SDK schema; not yet seen in a recording.
  Duration is measured from `status: compacting`.
- **Codex:** the `contextCompaction` item, with timing only. Codex reports no counts.
- A compaction is never inferred from context sizes.

### Tool results
`output_bytes` and `output_lines` of the whole result (stdout and stderr), measured before the 8 KB bound. The
retained size is that of the stored `output` itself.

### `agent.tool_started` additions

**`request_id`: the issuing request.**
- **Claude:** the message id that holds the `tool_use` block.
- **Codex and Gemini:** none. Their protocols do not name the issuing request.
- **The consuming request:** for Claude it is the first request after the result, because every request resends the
  whole history. That follows from the order of events and is not stored.

**`target`: one file read or written.**
- The fingerprint is SHA-256 over `kind` and the workspace-relative path, cut to 16 hex digits.
- Sources:
  - Claude: `Read`, `Write`, `Edit`, `MultiEdit` and `NotebookEdit`, plus a Bash command that only prints one
    file (`cat`, `head`, `tail`, `sed`, `nl`, `wc`, `less`, `more`; no shell syntax).
  - Codex: its own `commandActions` (exactly one `read`), or a patch of one file.
- Searches, other commands and Gemini have no target.
- Command arguments are never fingerprinted.

Diagnostics are journaled without marking the session active (`AgentService::record_diagnostic`), so watchdog and
status behaviour is unchanged.

## Consequences

- **Questions now answerable from the journal alone, per request:**
  - which request read the most tokens, and its context;
  - which tools ran before it, and how large their results were;
  - repeated targets across sessions and worktrees;
  - compactions;
  - the task's outcome, joined through the session, assignment and task.
- **Overhead.**
  - One small event per request, about 150–250 bytes. A 136-request turn adds about 30 KB.
  - Each event is one SQLite transaction and one bus notification.
  - There are no model calls and no external collector.
- **Privacy.**
  - Counts, ids, sizes and hashes only.
  - A path fingerprint is guessable from a known path, and the path itself is already journaled in the tool input.
    It adds grouping, not content.
- **Still not measurable.**
  - The token cost of one tool result: sizes are bytes, not tokens.
  - Codex and Gemini request ↔ tool links.
  - Gemini per-request usage.
  - Whether a behaviour was necessary.
- **Tests:**
  - `claude::wire` and `codex::protocol` tests: replays of recorded output, missing fields, compactions, sizes before
    truncation, targets.
  - `tests/codex.rs::request_records_and_tool_sizes_are_journaled_without_content`.
  - `envelope.rs`: old events decode.
