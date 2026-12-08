# ADR 0060: Claude sessions compact at 200k tokens

- Status: accepted for review (2026-12-07). Claude adapter only.

## Context

Every request of a member turn resends that turn's whole conversation, so a turn's input grows with requests ×
average context. Measured from the CLI transcripts of the operator's real teams (read-only):
- The largest member turns: 136, 81 and 71 requests. Context grew roughly linearly, from 16–18k to 363k, 240k and
  270k tokens. Input-side tokens were 25.7M, 12.3M and 12.3M.
- **What fills the context.**
  - Tool results: whole-file `cat`/`sed`/`Read` output, a 51k-character `server/index.js` and similar. About 20–35% of
    the carried input.
  - The agent's own tool inputs: files written with `Write`, and scripts in `Bash`. About 25–35%.
  - Thinking: about 10–15%.
  - Re-reads were rare (0–12k characters per turn). No single avoidable cause dominates.
- **Compaction works in Switchyard's sessions** (`-p --restricted`, VERIFIED in one lead transcript): an automatic
  compaction at 382k and 357k tokens, down to 34k and 41k. That is the CLI's default window for these models. The
  largest member turn peaked at 363k, just below it, so it never compacted.
- **The CLI 2.1.337 setting.** `CLAUDE_CODE_AUTO_COMPACT_WINDOW` (a size, minimum enforced) overrides the
  `autoCompactWindow` setting and the model default. Switchyard's env policy did not forward it.

A replay of the 74 Switchyard Claude transcripts with a 200k window is an estimate, not a measurement:
- Method: subtract the measured drop after each compaction (to 40k); count each compaction as one request reading
  the whole window.
- Input-side tokens: 172.1M → 138.3M (−20%).
- Long turns: −24% to −54%. Turns that stayed under 200k: unchanged.
- It cannot include re-reads after a compaction, or the compaction summary's quality.

## Decision

`claude::build_env` sets `CLAUDE_CODE_AUTO_COMPACT_WINDOW=200000` (`AUTO_COMPACT_WINDOW`) for every Claude session
Core starts. Core's value always applies: the policy never forwards a parent's value, and a test checks that.

## Consequences

- Long turns resend at most about 200k instead of about 380k per request. Short turns are unaffected.
- **Risks.**
  - A compaction drops detail, and the agent may re-read a file.
  - Each compaction takes time: 100–135 s measured.
  - 200k is the window Claude Code used for its 200k models, so the behaviour is the CLI's ordinary one, only
    earlier.
- **Unverified until the next real run:** that the CLI honours the variable in Switchyard's sessions (expect
  `compact_boundary` with `preTokens` near 200k), and the actual effect on tokens and quality.
- Codex and Gemini are unchanged. Codex compacts by itself: one measured compaction, in a resumed lead thread at about 244k of its 258.4k window, down to about 74k. No Codex member session exceeded 112k.

## Validation in the next real run (read-only, no new sessions)

- **The variable reaches the process.** While a session runs, `ps -E -p <pid>` (same user) shows
  `CLAUDE_CODE_AUTO_COMPACT_WINDOW=200000`.
- **Compactions.** In the transcripts: `system` entries with `subtype: compact_boundary`, with `compactMetadata.preTokens`
  (expected near 200k, against 357k–382k before), `postTokens` and `durationMs`. No compaction above about 210k means
  the CLI ignored the variable.
- **Effect.** Per-request context (input + cache read + cache write) before and after each boundary, and input-side
  tokens per turn from the journal. Compare with the replay estimate only after the run.
- **Rework.** After each boundary, count reads of files already read before it, repeated identical commands, and edits
  to files already edited. Add the turn's wall time spent in compaction.
