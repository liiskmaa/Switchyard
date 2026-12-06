# ADR 0052: Members' complete reports for supervisors

- Status: accepted for review (2026-12-05). Phase 1, step S1 of the mission-supervision plan
  (`docs/architecture/mission-supervision-plan.md`), after S2 (ADR 0051).

## Context

In the M8.3 self-development run, the lead could not see what its analyst found. The driver read
only `report["summary"]` (at most 2,000 characters) into `WorkerOutcome`, and the supervisor prompt
printed that one line. Findings, their paths, tests, open questions and blockers were stored in the
task's messages but never reached the lead. Raising the summary limit was ruled out: a longer free
text is still neither structured nor checked. The ways a turn ends ("reported", "unusable report",
"failed before reporting", …) existed only as outcome strings.

## Decision

1. **Report format v7** (`CONTEXT_VERSION` 7). Every report kind except triage may also carry:
   - `evidence` in each finding: what the finding rests on;
   - `tests_run: [{command, outcome: passed|failed|error|skipped, note?}]`;
   - `open_questions` and `blockers` (at most 20 each).

   All of these are claims, validated for size like the other fields.
2. **Digest, rebuilt from Core's records.** Before every supervision turn,
   `TaskService::reports` builds a `ReportDigest` (pure, `organization/digest.rs`) for each task in
   the supervisor's scope that has had a turn. It reads three records:
   - the report stored for that task's **last** org assignment (none if that turn did not report; an
     older report is not shown as if it were current);
   - the command ledger of that assignment's session (`agents::commands`, ADR 0051);
   - the workspace's changed files (Git).

   Nothing is stored twice, so a digest is the same after a restart. Reports are redacted again on
   the way in, because a digest reaches a prompt and a file.
3. **Claims checked against facts.** Each `tests_run` entry is matched against the newest ledger
   command with the same command line. Shell wrappers (`/bin/zsh -lc '…'`) and a `cd x && ` prefix
   are allowed; a command that merely contains the claimed one does not match. The result is
   `confirmed`, `CONTRADICTED` (the exit code disagrees), `not confirmed` (the provider reports no exit
   code, e.g. Claude, or it did not finish) or `not seen`. The verified part (Git, the command count
   and the failed commands, the fields the provider does not report) is always shown and labelled
   as Switchyard's.
4. **Budgeted prompt, complete file.**
   - A `Reported` checkpoint item shows its digest within `REPORTS_BUDGET` (24 KB), shared by the
     checkpoint's reports with at least 3 KB each.
   - Whole blocks are kept in this order: summary, blockers, question, open questions, test checks,
     findings, acceptance, changed files, proposed subtasks, details. Text inside a block is cut at
     1,500 characters.
   - What does not fit is named ("Not shown here (prompt budget): 4 findings, details"), with the file.
   - The full digest is written, redacted, to `.switchyard/report-<task>.md` in the briefing folder
     (the objective file's mechanism: Git ignores it, links are replaced, a project's own
     `.switchyard` is left alone).
   - Core rewrites the file before every supervision turn, so an agent's edit is not kept. A section
     "Members' full reports" lists the files.
5. **Report state.** `OrgTask.last_turn` (`TurnEnd`) records how the last work turn ended. The pure
   `report_state` combines it with the activity and the task's state: `working`, `reported`,
   `waiting` (a question), `blocked`, `unusable` (a report Switchyard could not use; the driver marks
   it with `UNUSABLE_PREFIX`), `no_report`, `failed_before_report`, `interrupted`, `cancelled`,
   `not_started`. Every task line in the prompt shows it, and so do `organizations.get` (`report_state`,
   additive) and the team panel ("Last turn").

## Consequences

- The lead can judge a member's work from its complete findings and Switchyard's own facts, without
  database or log access. Whether a real model uses them well is not shown by the fakes.
- Prompts grow by at most the budget. Large reports are cut with an explicit pointer, never
  silently.
- Agent reports remain claims. Nothing here completes, accepts or authorizes anything; a contradicted
  test claim is information for the supervisor.
- Not done (scope): intermediate progress reports (`kind: progress`), status of the running member
  and usage per member (S3/S4). Report files for coordination tasks: a sub-supervisor's "done" has
  no report message, so the digest lists only its state.
- Tests:
  - `switchyard-tasks` `organization::digest`: rendering, budget and omissions, test claims against
    the ledger, one state per way a turn ends.
  - `switchyard-core --test organizations`:
    - `the_lead_receives_a_members_complete_investigation_report`: an investigation with three
      findings with evidence, three claimed tests (confirmed, contradicted, not seen), open
      questions, a blocker and no file changes; the lead's whole prompt, the report file, Git clean;
      after a restart the file is rewritten and referenced again;
    - `an_unusable_report_is_shown_as_unusable`;
    - `a_failed_turn_ends_the_step_and_reaches_the_supervisor` (`failed_before_report`).

    The fakes save every turn's whole prompt for tests (`fake_support/report.rs`), because the
    journal keeps only the first 4 KB.

## Addendum: real-CLI acceptance fixes (2026-12-05)

Two real-CLI demo runs (a Claude lead, a Codex analyst) showed that the analyst's findings did not
reach the lead in structured form. In one run it wrote its report as Markdown with no block; in the
other its block had only `type` and `summary`, copied from the prompt's one-line example. Its
details stayed in the prose around the block, which the digest dropped. The digest also showed
failed commands' exit codes but not their output, so the lead could not see which test failed.

1. **Context v8.** Each role's prompt has a complete example block (investigation: findings with
   `evidence`, `tests_run`, `open_questions`, `blockers`; implementation; review), about an unrelated
   project so it suggests no answer. The prompt states that only the JSON in the block is the
   structured report and that findings and evidence belong inside it. A test parses every example
   with the role's own parser and checks that it has no gaps.
2. **The final message as a labelled fallback.**
   - `ReportDigest.final_message` is the member's last message without its report block, redacted
     and cut to `FINAL_MESSAGE_MAX` (16,000 characters). It is read from the journal, so nothing is
     stored twice.
   - The report file always has it, labelled as an unstructured claim.
   - The prompt shows it, within `FINAL_MESSAGE_BRIEF` (6,000 characters) and cut to the room left
     in the budget, only when there is no report (`UNSTRUCTURED MEMBER CLAIM`) or the report is
     incomplete (`SUPPLEMENTARY UNSTRUCTURED MEMBER CLAIM`).
   - It is never rendered as a finding.
3. **Incomplete reports.** `report_gaps` names what a report lacks: nothing but a summary, or
   findings without evidence. Question, blocker and triage reports are short by nature. A reported
   turn with gaps is `TurnEnd::Incomplete` and has the report state `incomplete` (Core reads the
   gaps from the stored report and passes `report_incomplete` with `Input::Worked`).
4. **No report is not an unusable report.** A turn that ends without a block has the outcome prefix
   `NO_REPORT_PREFIX` and the state `no_report` ("finished without a structured report").
   `unusable` ("unusable report block") is kept for a block Core could not accept. The three states
   have their own wire names, prompt labels and labels in the team panel.
5. **Failed commands' output.**
   - Each failed command in the ledger brings the end of its output: stderr when the provider reports
     it, otherwise its output (Codex combines both).
   - The text is redacted again and kept to `OUTPUT_TAIL` (1,200 characters), starting at a line
     boundary. The digest shows at most `MAX_TAILS` (5) of them, newest first, within `TAILS_BUDGET`
     (4,000 characters) in all, and names what it left out.
   - Each tail keeps its command, exit code and source. Successful commands bring no output.

   In the prompt this block follows the test checks and comes before the findings; with no report it
   comes before the final message.

Tests:

- `organization::digest`:
  - a complete report keeps its final message in the file only;
  - a missing report gives an unstructured claim, cut to its budget;
  - a partial report gives a supplementary claim;
  - failed-output limits;
  - a distinct state per ending.
- `context`: every role's example parses and is complete.
- `--test organizations`:
  - `a_missing_report_reaches_the_lead_as_an_unstructured_claim_with_failed_output`, which checks
    redaction and the tail bound;
  - `a_partial_report_brings_the_rest_of_the_final_message_to_the_lead`;
  - the complete-report and unusable-report tests are extended.

Recorded for later, not changed here: a lead's directive that both finishes the team (`done`) and
escalates to the user leaves the team "done" with an open question.
