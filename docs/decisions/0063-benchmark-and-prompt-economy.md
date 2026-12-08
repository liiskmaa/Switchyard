# ADR 0063: A fixed benchmark, cacheable prompts, context by reference, and fewer wasted turns

- Status: accepted for review (2026-12-08). Context v13. Not yet measured with real agents: the benchmark's baseline
  and a run on this code are the next step.
- Builds on ADR 0059 (fresh supervision sessions), ADR 0060 (compaction window), ADR 0061 (diagnostics), ADR 0062
  (fresh member turns). The ideas come from the review of the Paperclip orchestrator
  (`docs/research/2026-12-08-paperclip-review.md`), ranked by Switchyard's own measurements.

## Context

Measured on 2026-12-08 (ADR 0062's run):
- The "Shared engineering context" section was 53% of the lead's prompt (25 of 48 KB) and 39% of the engineer's. The
  objective was in it in full a second time.
- Two fresh lead sessions three minutes apart wrote 31k and 21k tokens to the provider's cache. Most of the prompt's
  fixed text (how to answer, the directive schema, the providers) came last, after the changing state, so no fresh
  session could reuse it.
- A lead turn waited for its own test run with `sleep` loops; every wait ended in another request with the whole
  context.
- Workflow steps and the operator's assignments still resume sessions, which grow to the 200k compaction window.
- The diagnostician spent 127k tokens in 4 requests on a case file Core had already gathered.
- Every new team plans and investigates from scratch, even after earlier teams in the project established the facts.
- Changes could only be judged by comparing different real tasks.

## Decision

1. **A fixed benchmark** (`crates/switchyard-core/tests/benchmark.rs`, `docs/architecture/benchmark.md`). Three
   fixture tasks (a bug fix, a two-file feature, an investigation with a written answer), each with a check Switchyard
   runs on the finished workspace. A real team runs them; tokens, requests, turns, compactions, supervision turns,
   corrections, wall time and pass/fail come from the journal and `organizations.get`, one JSON line per run,
   compared by `scripts/bench-compare.mjs`. Real runs use quota, so they are `#[ignore]`d; the harness itself is
   tested with the fakes.
2. **Fixed text first.** The lead's prompt starts with its role, how to answer, the providers, the project
   instructions and the objective/knowledge notes; `# This turn` starts the state. The member context (v13) starts
   with the report format, the reading and waiting notes and the project instructions; `# This task` starts the
   task's state, and a one-line reminder of the report closes it. Consecutive fresh sessions can read the fixed part
   from the provider's cache.
3. **Shared context by reference.** Core writes the context in full to `.switchyard/context.md` before every turn.
   Prompts keep every entry, but entries over 200 characters become their start and a pointer to the file, except
   the newest five decisions, entries about the tasks the turn decides on (supervisor) or the member's own task, and
   escalations and disagreements. The objective and criterion entries are left out of the lead's section: they are in
   its prompt already. Without the file, everything is in full as before.
4. **No waiting inside a turn.** Supervisors and members are told not to poll or `sleep`; a check runs once, in the
   foreground, with a time limit, and Switchyard starts the next turn when something changes. An instruction only.
5. **Rotation where sessions still resume.** A workflow step or operator assignment does not resume a session whose
   last turn read at least 100k tokens in one request (`ROTATE_CONTEXT_TOKENS`, half of ADR 0060's window); it starts
   fresh with Core's record of the role's earlier turns on the task (ADR 0062's `previous_turns`). A missing figure
   never rotates.
6. **A first turn that only described the work goes back to the member once.** Implementation, documentation or
   testing work whose first reported turn has no completed file change and no command in Core's record (`TurnChecks`,
   now with `changes`) goes back to its owner with "do the work now, or report the evidence that nothing has to
   change", without a supervision turn and without counting for the loop guard (`OrgTask.sent_back`, once per task).
   Corrected, retried or restarted work, investigations, and turns without Core's record go to the supervisor.
7. **The diagnostician answers from its case file** in one reply, without tools unless a decisive fact is missing.
   An instruction: the CLI's `--tools ""` would make it a rule, but needs verifying against the real CLI first.
8. **Project knowledge.** Before every lead and member turn Core writes `.switchyard/knowledge.md`: the decisions,
   findings and risks still in force of the project's five newest ended teams, bounded to 16 KiB, labelled with their
   status and as possibly outdated. Derived from their stored context, never stored a second time. The lead is told
   how many entries there are; the member's context names the file.
9. **The journal's prompt record** (`agent.turn_started`, 4096 bytes) keeps a prompt's first line and the part from
   its state heading on, instead of the fixed text that now comes first.

## Not decided here

- **Team templates** (a per-project team the user picks at start): they need a UI and the user's choice of what a
  template holds.
- **A cheaper model for side checks:** a setting the user chooses; no model list is added to Switchyard.

## Consequences

- Every rule above is measured by the benchmark before it is called a saving; until then they are expected savings.
- A long entry the turn does not decide on is one read away instead of in the prompt. The index names every entry.
- A member that truly has nothing to change spends one more short turn before its supervisor sees it.
- Knowledge from earlier teams can be stale; it is labelled as such and agents are told to check it against the code.

## Addendum (2026-12-08): fixes from the first benchmark comparison

`docs/research/2026-12-08-post-adr0063-benchmark.md` found two version-independent wastes:
- **Rejected lead directives, 1–3 per run** at about 15k tokens each. The lead marked a finding or progress entry
  "decided", or declared "done" before the required review existed.
- **A read-before-edit conflict** that cost a member turn.

1. **A status a supervisor may not give is lowered, not rejected.** A non-decision sent as "decided", or any entry
   sent as "verified", is recorded as "claim" (`directive::downgrade_statuses`, `Directive.adjusted`). The rest of the
   directive applies, and Core adds a verified observation naming each lowered entry. Lowering only takes authority
   away; nothing is ever raised. Kinds Switchyard records itself, and "superseded", are still refused. The schema line
   now says "decided" is for decisions.
2. **The lead knows about a required review before it plans.** When the project's M7 settings require a review, the
   fixed part of the lead's prompt has a "Before delivery" section: plan a review task owned by a specialist who did
   not do the work, depending on all other work, and say "done" only after it approved the current content
   (`Reports.review_required`). The gate itself is unchanged.
3. **Named code is read before it is edited.** The member context's note on `references` used to say not to read
   those lines again. It now says the text need not be read again to be understood, but a file must be read with the
   member's own tool before it is edited: Claude Code refuses an Edit on a file the session has not read, and the
   refusals count as failed operations (three interrupt the turn). Part of context v13 (unreleased).

Not yet measured with real agents.

## Addendum 2 (2026-12-08): unrated findings, and generated files

The rerun after the first addendum (`docs/research/2026-12-08-post-adr0063-benchmark.md`) found two member turns
spent again.

1. **A report was discarded for a finding without `severity`.** The finding also put its statement under
   `"finding"`.
   - `severity` is now optional. A finding without it is `Severity::Unspecified`, stored, shown and passed on as
     `unspecified`, never as an invented rating.
   - `"finding"` is read as the title when there is none.
   - The title stays required, and a missing one is named by the finding's number.
   - Migration 0015 rebuilds `findings` with the wider CHECK. No decision depends on a severity, so nothing downstream
     treats `unspecified` specially.
2. **A test run's `__pycache__/` outside the member's scope cost a correction.**
   - Core already judges out-of-scope files from Git's view of the workspace (`content_tree`: `git add -A` into a
     private index). Ignored untracked files are not changes; tracked changes and untracked files no rule ignores
     are. That covers repository, nested and `info/exclude` rules, in worktrees too.
   - The benchmark's `__pycache__/` counted because its fixture repository has no ignore rule for it. Nothing is
     hardcoded and the fixtures are unchanged, so that case is unchanged by design. Tests now pin the behaviour
     (`workspace_changes_follow_gits_ignore_rules`, `ignored_generated_files_are_not_outside_the_scope`).
   - The in-turn guard on an agent's own file-tool writes stays strict, ignored path or not: an agent writing there
     is a deliberate act, not generated output.
