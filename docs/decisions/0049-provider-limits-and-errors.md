# ADR 0049: Provider limits and errors: wait for the reset, tell the user what only they can fix

- Status: accepted (2026-11-30)

## Context

A turn that failed for a reason outside the work looked the same as any other failed turn: a reason
string. Each layer guessed from it:

- An engineering workflow retried the step **at once** (`MAX_RETRIES`). When the account was at its
  usage limit, the retry failed the same way. The workflow then waited with "ended without a report
  again", which did not name the limit or when it ends.
- A team marked the provider out for a fixed hour (`OUTAGE_MS`) after a repeated failure. That is too
  long when a five-hour window resets in ten minutes, and too short when a weekly limit was reached.
  Nothing continued once the limit reset.
- A refused login or a billing error was retried like a transient failure, and the user was not told
  what to do.

The CLIs report all of this in typed form. Claude Code 2.1.332 (from its bundled SDK schema) sends
`rate_limit_event {rate_limit_info: {status: allowed | allowed_warning | rejected, resetsAt (Unix s),
rateLimitType: five_hour | seven_day | …}}`. It puts an `error` kind on the synthetic assistant message
(`rate_limit`, `authentication_failed`, `billing_error`, `overloaded`, …), and `api_error_status` (plus the
internal `api_error`, e.g. `usage_limit_reached`) on the result. Codex 0.166.0 puts `codexErrorInfo` on
the turn's error (`usageLimitExceeded`, `rateLimitExceeded`, `unauthorized`, `serverOverloaded`,
`httpConnectionFailed {httpStatusCode}`, …) and sends the account's windows (`usedPercent`,
`resetsAt`) in the thread-less `account/rateLimits/updated`. Gemini over ACP answers `session/prompt`
with JSON-RPC error `429` and Google's text with the retry delay.

## Decision

1. **Adapters classify a failed turn** from those typed fields. Text and HTTP status are a fallback
   only (`switchyard_agents::failure`), and only prose is classified, never codes such as
   `terminal_reason`. The provider-neutral result is `ProviderFailure {kind, resets_at_ms?,
   retry_after_ms?, message}`. `kind` is one of `usage_limit`, `rate_limit`, `overloaded`, `network`,
   `auth`, `billing`, `model`, `context_window` or `other`. A Claude `rate_limit` error while the
   unified limit is `rejected` is a usage limit with that window's reset. A Codex usage limit takes the
   latest reset of the exhausted windows. Claude's `allowed_warning` and `rejected` statuses also
   become an `agent.warning` once per change ("the five-hour limit is nearly used up").
2. **Core records it** on `agent.turn_completed` as `failure {kind, retry_at_ms?, reset_known,
   message}`. `retry_at_ms` is the provider's reset when it gave one. Otherwise it is Core's default
   wait for the kind: an hour for a usage limit, 5 min for an overload, 2 min for a rate limit or the
   network. It is absent when only the user can fix the failure (`auth`, `billing`, `model`). The
   field is additive (no protocol version change).
3. **The drivers read it from the journal**, never from an agent's text. The failure is on the
   `agent.turn_completed` the reaction processed last, which is the assignment's `last_event_seq`.
   `tasks/setbacks.rs` turns it into a `Setback`, with a remedy that names a real action. Failures of
   other kinds keep their earlier handling.
4. **Engineering workflow**: `Input::ProviderFailed` replaces `Ended` for a setback. The step does not
   retry into the limit. It waits with the cause, and with `retry_at_ms` when the setback clears with
   time. The watchdog loop sends `Input::RetryDue` once that time has come, and the step runs again
   with the same binding. This happens at most `MAX_AUTO_RETRIES` (3) times in a row. After that the
   user decides. A refused login, billing or model failure waits for the user with the remedy and is
   never run again by the clock.
5. **Team**: an `Outage` carries `until_ms` (the reset). A specialist's limit holds its task `Ready`
   (not an attempt, not a round of work) instead of bouncing it to the lead. The lead is likely on the
   same provider. A lead's limit re-queues its checkpoint without using supervision budget. When
   nothing else can run, the team waits with `resume_at_ms`, and the watchdog's `Tick` continues it at
   the reset, at most `MAX_AUTO_RETRIES` times without a turn that ran. Work for providers that are
   not out goes on meanwhile. What only the user can fix stops for the user with the remedy.
6. `WorkflowInfo.retry_at_ms` tells the UI when the work continues by itself. The task page says
   so, in the user's local time, and says that nothing is needed from them.

## Consequences

- A usage limit costs no failed retry and needs no user action. The work continues when the limit
  resets, which is what someone on a subscription plan expects.
- Running a step again after its provider's wait is an automatic action of the same kind as the
  existing single retry. It starts the same step with the same binding; policies, approvals and limits
  apply as always. It is not a restart after a Core restart: interrupted steps still wait for the user.
- Models and providers are never substituted. Moving work to another provider stays the lead's
  decision (teams) or the user's (workflows).
- The Claude classification follows the 2.1.332 schema. The fake Claude plays that shape
  (`api_error` steps). A real `rate_limit_event` with `rejected` has not been recorded as a
  fixture yet. When one is seen, re-record it (sanitized) and keep the fake in sync.
- Team fault matrix: `*_at_usage_limit` cases at every step, which must finish without the user.
