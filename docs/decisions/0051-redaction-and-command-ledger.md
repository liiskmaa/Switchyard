# ADR 0051: Redaction boundary and the command ledger

- Status: accepted (2026-12-05). Phase 1, step S2 of the mission-supervision plan
  (`docs/architecture/mission-supervision-plan.md`).

## Context

Mission supervision (S1–S7) shows much more of what agents did: command lines, exit codes,
durations, stdout and stderr, and full reports. Agents read `.env` files, print tokens, pass
passwords as flags, and their CLIs echo API keys in error messages. Before this ADR, the journal,
IPC results, live text and Core's log carried all of that verbatim. Showing more output without a
redaction boundary would have exposed more secrets. The rule set by the user: there is no new
exposure before a reliable boundary exists; new data is redacted before persistence, history
before display or retrieval, and existing history is assessed.

## Decision

### 1. One redaction function

`switchyard_events::redact` is pure and is the only implementation. Every boundary calls it.

- **Registered literals.** Core registers the values of its own secret-named environment variables
  at start (`lifecycle::start`). Each agent process registers the secret-named variables of its own
  environment when it is spawned (`process::spawn`). Names match
  `secret|token|passwd|password|passphrase|api[_-]?key|access[_-]?key|private[_-]?key|secret[_-]?key|credentials?`.
  Values shorter than 8 characters are not registered. These values are replaced wherever they
  appear, in any form of text.
- **Pattern rules.**
  - PEM private-key blocks.
  - Known token shapes: `sk-ant-`, `sk-`/`sk-proj-`, `gh[pousr]_`, `github_pat_`, `glpat-`,
    `xox?-`, `AKIA`/`ASIA`, `AIza`, `[rs]k_live_`/`_test_`, `npm_`, and JWTs.
  - Credentials in URLs (`scheme://user:pass@`).
  - `Authorization: Bearer|Basic …`.
  - `NAME = value` and `"name": "value"` assignments with a secret name.
  - `--name value` / `--name=value` flags with a secret name.
  - JSON objects: the value of any key with a secret name.

  Values that look like code are left alone: references such as `$X`, `${X}`, `<...>`, `process.env.X`
  and calls, and runs of a single character. This keeps code and reports readable.
- The replacement is `[redacted]` (`redact::MARK`). Redaction is idempotent. If the rules fail to
  compile, the function fails closed and the whole text becomes the mark.

### 2. Where it applies

| Path | Boundary |
|------|----------|
| Journal, new events | `storage::events::append` redacts the payload **before** the insert. The bus publishes the envelope returned by `append`, so subscribers see only the redacted form. |
| Journal, history | `RawEvent::into_envelope` redacts on read, so every reader gets the redacted form: `events.read`, subscriptions' catch-up, reactors, projections, and the ledger. |
| Other stored agent output | `approvals.request`, `policy_evaluations.input`, `sessions.failure`, task findings, and task messages from agents and Core are redacted on insert. |
| IPC | `Reply::encode` redacts every method result. A client never receives unredacted text, whatever the table it came from. |
| Live text | `LiveHub` passes thinking and text deltas through a `StreamRedactor` (§3). |
| Core's log | The tracing writer redacts each formatted record before writing to stderr. The desktop app saves stderr as `logs/core.log`. |

### 3. Streaming

A secret can arrive split across deltas. The `StreamRedactor` releases only a prefix it can prove
to be final. It holds back the last `held_tokens()` whitespace-separated tokens: at least 3, the
most any rule spans (an assignment `NAME = value` is three tokens, a flag or `Bearer x` two, a
shape or URL one), or more if a registered literal contains spaces. A cut is accepted only when
`redact(head) + redact(tail) == redact(head + tail)`. This proves that no match crosses the cut,
for every rule, including registered literals with spaces. Text after an unterminated
`-----BEGIN` is held until its `-----END`. The final `-----END` arrives at the end of the message
(or the turn), when the rest is released redacted. Snapshots return only the released text. The
cost is a short delay of about three words in live text. The journal's complete message is redacted
as a whole and is not affected.

### 4. Content written by the operator

The operator writes some content that Switchyard must use exactly as written: policy rules (they
must match the agent's input), validation commands (they are run as written), and operator messages
and task text (the agent is told exactly that). These are stored as written, but:

- every IPC result that serves them is redacted;
- the journal events that carry them (`policy.rule_changed`, `integration.validation_command_changed`,
  `agent.turn_started`) are redacted like any other event;
- copying a redacted display back is refused. A rule create/update whose condition contains
  `[redacted]` is refused (`invalid_rule`). An edit that leaves the conditions unchanged omits them,
  and the stored ones are kept; the desktop form does this. `integrations.set_command` refuses an argv
  containing the mark.
- **Validation authorization stays bound to the exact stored command.** The plan serves a redacted
  `command_line` together with the command's `version`, its `updated_at`, which every upsert moves
  strictly forward. An authorization matches if its line is identical to the raw line. It also
  matches if the raw line redacts to a different text, that redacted text is the authorization's
  line, **and** its `version` is the stored one. A command changed after the plan was read, such as
  a different secret or other arguments that redact to the same display, is therefore not
  authorized.

### 5. The command ledger

Tool events carry typed fields. `agent.tool_started` carries `command` and `cwd`.
`agent.tool_completed`/`agent.tool_failed` carry `exit_code`, `duration_ms` (measured by Core from
the start event), `run_ms` (reported by the CLI) and `stderr`. Output is kept from its head and
its tail (`truncate_middle`). `commands.list` pairs them into calls. It is a projection of the
journal, nothing is stored twice, and the result is the same after a restart. Fields a provider does
not expose are listed in `not_exposed` and never shown as 0:

| Provider | Not exposed |
|----------|-------------|
| Claude | `exit_code_on_success` (a non-zero exit is read from the result's `Exit code N` line, ADR 0036 addendum), `run_ms`, `cwd` |
| Codex | `stderr` |
| Gemini | `exit_code`, `run_ms`, `stderr` |

## Guarantees and limits

What is guaranteed:

- Every value of a registered secret is replaced on every path in §2, live text included, whether
  or not it contains spaces.
- Text matching a rule is replaced on the same paths.
- No unredacted byte of stored data leaves Core through IPC or its log.

The limits:

- **Rules are heuristics.** A secret with no known shape, no secret-named context and no
  registration is not found: for example a bare random password in prose, or a key under a name
  such as `MYSERVICE_PW`. A quoted value with spaces (`PASSWORD="two words"`) is not matched by the
  assignment rule. False positives replace harmless text that looks like a secret.
- **At rest.** Events and agent output written before this ADR remain in the database unchanged.
  They are redacted on read, but anyone who can read the database file can read them. The append-only
  triggers forbid rewriting them, and this ADR does not change that. Operator-authored content,
  policy-rule revision snapshots, task text and team state are stored as written by design (§4).
- **Agents.** Registration covers the environments that Core and Switchyard's agents were given. A
  secret an agent reads from a file is caught only by a rule. An agent can still see, use or send
  anything it can read. Redaction protects what Switchyard stores and shows; it is not a sandbox.
- **Other copies.** The CLIs keep their own transcripts (for example Claude's `~/.claude/projects`,
  Codex's `~/.codex/sessions`). Switchyard does not control them.
- **Delay.** Live text lags about three words behind. Text after an unterminated `-----BEGIN` waits
  for the end of the message.

## Remediation of existing history (proposed, not done)

`examples/redaction_scan.rs` opens the database read-only and reports counts per table/column and
rule, never values. It found 60 values that probably contain a secret (see the S2 acceptance report).
Rewriting the journal is outside this ADR. The options, for the operator to choose:

1. **Leave it.** IPC already redacts it. Restrict access to the data directory (it is the user's
   own `Application Support`).
2. **Offline scrub.** With Core stopped and the database backed up, a one-off tool redacts the
   affected rows in place. The append-only triggers are dropped for that transaction only and
   recreated, and a `core.history_redacted` event records the counts. Then `VACUUM`, so the old
   pages do not survive in free space or the WAL.
3. **Rotate.** Rotate any credential the scan points to; this is necessary whatever else is chosen.

## Consequences

- No new output was exposed before the boundary existed. S1's full reports and S4's views reuse it.
- Every new path that stores or serves agent text must go through these boundaries. The tests below
  name each one.
- Tests:
  - `switchyard-events`: rules; streaming at every split position, char by char, in pieces, and for
    long and spaced values.
  - `switchyard-storage`: before persistence; history on read.
  - `switchyard-core`:
    - `--lib`: IPC, live text and snapshots, the log, the ledger projection;
    - `--test commands`: per-provider ledger, redacted approval, restart;
    - `--test integrations`: exact-command authorization, refused redacted conditions.
  - Web: `ledger.test.ts`.
