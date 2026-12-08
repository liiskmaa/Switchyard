# ADR 0062: Fresh member turns, named code, self-accepted small tasks, fewer repeated checks and diagnoses

- Status: accepted for review (2026-12-08). Changes how team members' sessions start and what supervisors are told.
  Context v12.
- Builds on ADR 0059 (fresh supervision sessions and its recovery addendum), ADR 0050 (diagnostician), ADR 0051
  (command ledger), ADR 0060 (compaction window), ADR 0061 (diagnostics).

## Context

The first run with ADR 0061's diagnostics (self-development team, 2026-12-08, 00:00–00:14) measured, since the
restart: 876,232 tokens sent in 23 requests, 751,289 of them cache reads.

**The engineer's turn: 10.3 min, 15 requests, 855,329 tokens.**
- It resumed its own session from earlier turns, whose context was 206,977 tokens. Claude compacted it to 12,847 tokens
  (the first real compaction under ADR 0060).
- The compaction's own request is in the turn's total but not in the request stream. The difference between the two
  is 204,879 input and 7,123 output tokens: a quarter of the turn.
- Its first request after compaction was 32.8k tokens; the context grew to 51k.
- About 10 of its 15 requests read and searched code. The lead's instruction had already named that code.
- 273 s went on two `cargo` commands.

**The diagnostician: 126,890 tokens, for nothing.** It diagnosed a wait whose only remedy was the user's approval of
the lead's proposed retry, which the user was giving.

**The earlier lead review (2026-12-07): about 15 minutes of builds**, re-running checks whose results Switchyard
already had.

## Decision

1. **Fresh member turns (context v12).**
   - A team member's assignment (`org:` step key) never resumes an earlier session; other work still does.
   - Its context gets `previous_turns`: Core's record of its newest three earlier turns on the task, of the same role,
     rendered by `organization::recovery::render_for(.., Audience::Member)`. Older turns are counted.
   - The record is built from the command ledger within each assignment's own time (a session may have served several
     turns before v12) and from the turn's messages. It shows:
     - each command once, with its latest run's result;
     - the files read, searched and changed;
     - the member's own text and report, marked unverified;
     - the reason the turn ended.
   - It points the member to `git status`/`git diff`, since its changes are in the workspace, and it never replaces
     the supervisor's instructions.
   - It is bounded by `RECOVERY_BUDGET` (6 KiB). Detail steps down (shorter output ends and text, then fewer listed
     commands and files) and a final cut never drops the closing guidance.
2. **Named code (`refs`).**
   - A task, or a `correct` or `reassign` assessment, may name up to 8 workspace-relative files or `path:FROM-TO`
     ranges (at most 400 lines each; `parse_ref`, refused otherwise with what to send instead).
   - The team task keeps the latest refs. The member's brief carries them, and Core reads them from the workspace into
     the context's `references` section: redacted, at most `MAX_REFERENCES_BYTES` (24 KiB), with line numbers.
   - A file without a range gives its first 200 lines.
   - A missing file or range is named, never skipped.
   - The member is told not to read those lines again unless it changes them.
3. **Self-accepted small tasks (`auto_accept`).**
   - The lead may mark an implementation, documentation, testing or investigation task `auto_accept`.
   - Core accepts its report without a supervision turn only when all of these hold (`organization::auto_accepts`):
     - the outcome is a delivery and the report is complete;
     - no files changed outside the task's scope;
     - Core's ledger records at least one command, none failed and none unfinished (`TurnChecks`, computed only for
       such tasks);
     - the report claims every acceptance criterion met.
   - Anything else goes to the supervisor as before.
   - The acceptance is a `decided` deliverable entry from `core` that names what it rests on. The objective passes
     the review gate if the project requires one, and the user's delivery approval.
4. **Leads do not re-run verified checks.**
   - The review item tells the supervisor that Switchyard's record of a member's commands is verified. It is not to
     run builds, lints or tests again to confirm them.
   - It may run a check only when the record is missing, a command failed or has no recorded end, or the files changed
     since; and then only the narrowest command.
   - This is an instruction, not an enforcement.
5. **No diagnosis of a wait for the user's decision.** A proposed intervention awaiting the user's approval counts as
   an open question for the watchdog (`question`), like an escalation, so neither the diagnostician nor the
   stuck-work checks act on it.

## Not done, and why

- **Core runs the checks itself.** Nothing approved exists to run: this project has no validation commands. Running an
  agent's own commands would add runs rather than remove them. Doing it needs configured validation commands and
  the delivery validation runner for teams.
- **A pre-check of provider limits before a turn.** The measured loss (4.58M tokens) came from a limit reached during a
  turn; a pre-check cannot prevent that. Fresh turns keep such a turn's work.
- **Model per kind of work.** It is already the user's setting (`overrides`, `estimates`); Switchyard never substitutes
  a model.
- **Sub-agents** stay off (the user's decision): their tool calls would need to pass Switchyard's permission path.

## Consequences

- **A member's next turn:** it starts at about its prompt plus the record (≤ 6 KiB). Tonight's engineer started from a
  206,977-token history and its compaction. The real record of its three earlier turns (70 calls) measures 5,368 bytes.
- **The member's context:** it no longer remembers its earlier conversation, only Core's record and the workspace. A
  detail missing from the record must be re-read.
- **Leads:** a correction can carry the code it is about, so the member skips the search. An `auto_accept` task saves a
  supervision turn (about 60k tokens tonight) when its report is clean.
- **Unmeasured until a real run:** whether members read less, whether leads use `refs` and `auto_accept` well, and
  whether leads stop re-running checks.

## Tests

- **`organization::recovery::tests`:** the member wording; budgets, with the closing guidance never cut.
- **`organization::tests`:**
  - `a_supervisor_names_the_code_its_specialist_needs`;
  - `a_clean_report_on_an_auto_accept_task_is_accepted_without_a_supervision_turn` (every condition that sends it to the
    supervisor);
  - `the_supervisor_is_told_not_to_rerun_verified_checks`.
- **`tests/organizations.rs`:**
  - `a_members_next_turn_is_a_fresh_session_with_its_earlier_turn_recorded`: two sessions, not resumed; the earlier
    command, the file changed and the report; the named code, and a missing file named;
  - `a_clean_report_on_an_auto_accept_task_needs_no_lead_review_turn`;
  - `a_wait_for_the_users_decision_on_an_intervention_is_not_diagnosed` (fails without the change).
