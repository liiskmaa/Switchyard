# ADR 0059: A fresh session for every supervision turn

- Status: accepted for review (2026-12-07). Changes ADR 0035/0036 ("supervisors run their own read-only sessions,
  resumed at each checkpoint"). Builds on ADR 0052 (reports rebuilt before every supervision turn), ADR 0054 (team
  status) and ADR 0057 (budget section).

## Context

A team's lead resumed its own session at every checkpoint. Core sent it a complete supervision prompt each time. That
prompt is rebuilt from Core's state before every turn: organization, tasks, attention items, current context, members'
reports, team status, budget. With a resumed session, every request of a turn also carried every earlier turn:
superseded prompts and the tool output read then.

Measured in the journal and the CLI transcripts of the operator's real teams (read-only, 7 December 2026):
- **Lead sessions used 30.2M of the 118.6M tokens journaled with usage (25%).**
  - Claude: 3 sessions, 47 turns, 22.7M.
  - Codex: 2 sessions, 40 turns, 7.5M.
- **Context grew with every turn, not with the work.**
  - In the largest Claude lead session, the context at the start of turn 14 was 349k tokens, for a 22.5k-token
    prompt.
  - The Codex leads grew by about 3–4k tokens per turn, even on turns that read nothing.
- **79% of that Claude session's 25.0M tokens (19.8M) was earlier turns' history resent.** Computed as each turn's
  starting context minus the 9.8k-token base and its own prompt, times its requests.
  - This is an upper bound on the saving. A fresh lead may re-read some files its predecessor had read; that share
    is not measured.

## Decision

- `run_supervision` always starts a new read-only session on the lead's provider and model. It never resumes the
  previous supervision session.
- `OrgState.sessions` keeps the latest session (interruption, watchdog). `supervisor_sessions` maps every one of them
  to the supervisor, so usage attribution (ADR 0053) is unchanged.
- The rejected-directive item no longer assumes the lead remembers its rejected directive. It says the directive came
  from an earlier turn and is not shown.
- Members' assignments are unchanged: a member's follow-up turn still resumes its session, since it continues its own
  work.

## Consequences

- A supervision turn costs the prompt plus that turn's own reads. The cost no longer grows with the number of earlier
  turns (quadratic before, linear now).
- The lead loses its private reasoning from earlier turns. Everything it decided is in the prompt: agents, tasks,
  acceptance criteria, accepted and rejected outcomes, context entries, reports.
  - Risk: a lead re-reads a file it had read before. That is bounded by one turn's reads; before, the same content was
    resent with every request of every later turn.
- Prompt caching across turns is lost. The cached prefix (system prompt and tools) still caches between requests and
  between sessions.
- No new state, event or protocol change.

Test: `organizations.rs::usage_is_attributed_to_members_tasks_and_models_and_adds_up` asserts three lead turns in three
sessions.

## Validation in the next real team run (read-only, no new sessions)

- **Sessions.** Each `organization.supervision_started` is followed by a new session id. In `OrgState.supervisor_sessions`
  there is one entry per supervision turn, and no supervisor session has `agent.session_resumed`.
- **Tokens per lead turn.** Read from `agent.turn_completed` usage of those sessions.
  - Baseline before this change: Claude leads about 484k per turn (22.7M over 47 turns); Codex leads about 186k
    (7.45M over 40).
  - Expected: roughly the prompt plus that turn's own reads, flat across turns.
- **Repeated instruction reads.** Count `Read`/`cat` of `CLAUDE.md`/`AGENTS.md` per lead transcript (Claude:
  `~/.claude/projects/<workspace>/<native id>.jsonl`; Codex: `~/.codex/sessions/**/rollout-*<native id>.jsonl`). Expected:
  one per turn. That is this change's added cost.
- **Whether Core's state was enough.** Directives rejected per supervision turn (baseline 39 per 137 supervision starts).
  Rejections for agents or tasks that already exist. Questions re-asked after the user's answer. Accepted tasks delegated
  again.

## Addendum (2026-12-07): a rejected directive is shown to the next session

**Defect, found in the first real run.**
- A lead's review turn (681k tokens, about 15 minutes of builds) ended with a directive that marked a finding
  `decided`.
- Core rejected the whole directive.
- The next, fresh, session was told only that an earlier directive had been rejected, so it started the review again.

**Fix.** The rejected block's JSON (redacted, at most `MAX_DIRECTIVE_BYTES`) travels with the retry:
`Input::Supervised.block` → `CheckpointItem::Rejected.directive`. The prompt shows it beside the exact error, states
that nothing in it was applied, and asks the lead to correct only what the error names.

**Validation errors.** Context-entry errors now name every bad entry at once, with the values allowed instead.

**Rejection stays whole.** `apply_directive` is atomic by design: its parts can reference each other (tasks, owners,
dependencies, assessments, context `supersedes`), and the error must cost the lead one request, not the review.

**Compatibility.** State saved before this loads unchanged (`directive` is optional).

**Tests:**
- `organization::tests::a_rejected_directive_and_its_error_reach_the_next_fresh_turn_and_nothing_is_applied`,
  `every_invalid_context_entry_is_named_at_once` and
  `a_rejection_without_a_block_and_old_saved_state_keep_the_old_wording`.
- `tests/organizations.rs::a_rejected_directive_is_shown_to_the_next_fresh_lead_session_and_corrected_once`.

## Addendum (2026-12-07): an unfinished turn is continued, not repeated

**Defect.** A lead turn interrupted by a pause, a crash, a restart or a provider failure left nothing for the next
fresh session. In the first real run the interrupted retry turn had spent 451k tokens on a review; the next session
would have started that review again.

**Fix.** Lead sessions stay fresh (this ADR holds): no session is resumed, and nothing depends on a provider's own
session files.
- Core records the running turn's session in `OrgState.supervising_session` when it starts it.
- A turn that ends without an accepted directive (`Input::Interrupted` while supervising, or
  `Input::SupervisionFailed`) is asked again with `CheckpointItem::Unfinished { session, why, earlier }`.
- Before the next turn, Core rebuilds that session's record from its own journal (`TaskService::recovery`) and the pure
  `organization::recovery::render` turns it into one prompt section. It is never stored.

**Sources.** Each call's state comes from the command ledger (ADR 0051), paired from `agent.tool_started` /
`tool_completed` / `tool_failed`; never from a start alone.
- completed: an end with no failure and no non-zero exit code;
- failed: a failed end or a non-zero exit code, with the exit code when the provider reports one (named as missing
  only for a failed call, and never for a provider that reports none);
- not run: denied or stopped before it ran;
- no recorded end: started, and the session ended first. It may have run partly or fully; its side effects are named
  as unknown.

Output ends come from the ledger's stored output (stderr for a failed call when separated), redacted again, labelled
when Core stored only part of it. File activity (read, search, change) comes from the calls' own inputs: Claude's
`file_path`/`path`/`notebook_path`, Codex's patch `changes[].path`, ACP's `locations[].path`. The supervisor's own text
comes from the turn's `agent.message` events and is shown as UNVERIFIED notes, never as a finding or decision.

**Token bounds.**
- Commands are listed once each, with their latest run and a count. Files are listed once per kind. End reasons are
  listed once.
- Output ends: 600 characters for a failed command, 240 for a completed one.
- Text: 1,500 characters, newest turn first.
- At most 24 commands and 30 files per kind.
- At most three unfinished turns are kept (`recovery::MAX_UNFINISHED`); older ones are counted.
- The whole section is at most `RECOVERY_BUDGET` (6 KiB). When it would exceed that, detail is reduced step by step
  (shorter output ends and text, then lists only), then the section is cut.
- No raw conversation is replayed.

**Measured.** The real 20:20 interrupted turn (14 calls) became a 4,366-byte section; with the 22:26 turn added,
5,540 bytes. The end-to-end test's two-turn section is 1,719 bytes.

**Safety.**
- Nothing is rerun. An accepted directive consumes the checkpoint.
- The section says the state above is authoritative.
- A completed command proves only that it ran.
- A call with no recorded end must be checked before relying on it or running it again.

**Compatibility.** `supervising_session` and `earlier` are optional; state saved before this loads unchanged, and an
older retried checkpoint has no `Unfinished` item.

**Not covered.**
- Text the supervisor was still streaming when it stopped (only complete messages are journaled).
- A command's partial output while it ran (the ledger stores output at its end).
- Calls of the unfinished turn that repeat a member's commands are not cross-checked against the members' reports.

**Tests:**
- `organization::recovery::tests::*`: states, every kind of call, deduplication, missing exit codes, partial output,
  budgets, several turns' notes, every provider's file inputs.
- `organization::tests::an_unfinished_supervision_turn_reaches_the_next_fresh_session` and
  `state_saved_before_unfinished_turns_were_kept_still_loads`.
- `tests/organizations.rs::an_interrupted_lead_turn_is_continued_by_the_next_fresh_session`. A Claude lead turn reads a
  file twice, runs a completed and a failed command, starts one that never ends, writes a note and dies; a second turn
  dies too. The third fresh session receives both records, merged, and nothing was rerun.
