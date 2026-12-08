# Tasks and multi-agent collaboration (milestone 6)

Tasks let the operator coordinate native agents on one piece of work. One agent investigates,
another implements, a third reviews, and Switchyard keeps the durable record. Core coordinates;
every decision stays with the operator. Decisions: ADRs 0023–0027.

## Model

```text
Project ─┬─ Task ──(depends on)──► Task          tasks, task_dependencies
         │    ├─ Assignment (role, provider, workspace) ─► Session (access: write | review)
         │    ├─ Message (structured, durable; from agent / operator / core)
         │    ├─ Finding (from reports; open → resolved)
         │    └─ Proposal (a proposed subtask; pending → approved | rejected)
         └─ Workspace (one task's open assignments at a time)
```

- **Task**: title, description, kind, priority, acceptance criteria, status, result, history. It is
  independent of sessions and survives them.
- **Assignment**: one role (`investigate`, `implement`, `review`) on one task, given to one provider
  (`claude_code`, `codex`) in one workspace. It stores the task context exactly as sent and the
  outcome. A task has at most one open assignment.
- **Session access**: implementation and investigation sessions have `write` access; review
  sessions have `review` access (file changes blocked, commands always ask).

## Lifecycle

```text
draft ─publish─► ready ◄──────────────┐          blocked (dependencies, or an agent's blocker)
                  │ assign            │ cancel/retry      ▲
                  ▼                   │                   │
               assigned ─start─► in_progress ─report─► awaiting_review ─assign review─► assigned ─► in_review
                                      │                   ▲  │  │                                   │
                                      └─session ended─► failed  └─ complete (operator) ─► completed  │
                                                          ▲                                         │
                                                          └──────────── verdict ◄────────────────────┘
```

`awaiting_review` is the operator's turn. From there the operator:

- completes the task;
- assigns a review;
- assigns another implementation (open review findings go into its context);
- fails or cancels the task.

A review verdict (`approved`, `changes_requested`, `rejected`, `blocked`) returns the task to
`awaiting_review`; it never completes it.

## One assignment, step by step

1. `tasks.assign` checks:
   - the provider is available and routes permission requests (capability `supported`);
   - the workspace belongs to the project;
   - no other task has an open assignment in that workspace;
   - the task status fits the role.

   The assignment row, a `task_assignment` message and `task.assigned` are written in one transaction.
2. `tasks.start_assignment` builds the `TaskContext` (v1) from the task, its dependencies' accepted
   results, the open findings (for an implementation), pending operator notes and the standard
   restrictions. Since context v4, an implementation or review also gets `investigation`: the
   task's latest investigation report (summary and details, a claim) and `files_read`, the
   workspace files that investigation's session opened, read by Core from its tool calls in the
   journal (at most 40, workspace-relative), so the role starts there instead of exploring the
   repository again. For a review it also fingerprints the workspace. It then starts a session, or
   resumes the task's earlier session for the same role, provider and workspace, so the agent keeps
   its conversation. If Core is still stopping the session that just reported in this workspace,
   the start waits for that stop. Core never stops any other session: one the operator started or
   resumed by hand makes the start fail with `workspace_occupied`.
3. In one transaction it:
   - marks the assignment active;
   - stores the context and fingerprint;
   - sets `last_event_seq` to the journal head;
   - moves the task to `in_progress` / `in_review`;
   - marks notes delivered.

   Only then does it send the rendered context as the first message.
4. The **reactor** (a bus subscription to `agent.turn_completed`, `agent.exited`, `agent.failed`)
   handles each turn of the session:
   - it collects the turn's assistant text and parses the last `switchyard-report` block;
   - for a review, it re-scans the workspace;
   - in one transaction it advances `last_event_seq`, records the message, findings and proposals,
     ends the assignment and moves the task.

   After a final report, the session is stopped so the workspace is free for the next assignment.
5. If a turn has no usable report, it is recorded as `malformed_report` (or `status_update` for an
   interrupted turn), and the assignment stays active. The operator can send a note, which goes to
   the running session as its next message. A `question` report behaves the same way.
6. If the session ends before reporting, the assignment fails. An implementation task becomes
   `failed`, and the operator can retry it; a review returns to `awaiting_review`.

## The report block

The context asks the agent to end its final message with one block:

````text
```switchyard-report
{"type": "review", "summary": "…", "result": "changes_requested",
 "findings": [{"severity": "medium", "title": "…", "path": "src/a.rs", "line": 3, "suggestion": "…"}],
 "acceptance": [{"criterion": "…", "met": false}]}
```
````

Allowed types per role:

| Role | Allowed types |
|---|---|
| investigate | `findings`, `proposal` (with `proposed_subtasks`), `triage` (with `decision: fix\|dispute`, ADR 0038), `blocker`, `question` |
| implement | `implementation` (with `changed_files`, `acceptance`, `tests`: the test commands Core runs before review, ADR 0039), `proposal`, `blocker`, `question` |
| review | `review` (with `result`), `blocker`, `question` |

Limits: 6 KiB of JSON, a 2000-character summary, 50 findings, 10 proposed subtasks, 20 test commands. Unknown fields
are kept in `unexpected_fields` and ignored. Context v5 adds `organization.objective_file` (see organizations.md); v6 adds `project_instructions`, the project's instruction files present in the workspace, with what each role does with them. v7 (ADR 0052) lets every report kind but triage add `evidence` per finding, `tests_run` (`{command, outcome: passed\|failed\|error\|skipped, note?}`), `open_questions` and `blockers` (20 each); a team's supervisor receives them, with the claimed tests checked against Core's command ledger. v8 (ADR 0052 addendum) gives each role a complete example block and states that only the block is the structured report; text outside it reaches a supervisor only as a labelled unstructured claim. Journaled agent text is capped at 64 KiB per message (8 KiB until 2026-12-01), so
the context asks for a short final message, and a report lost to truncation is recorded as such. v11 adds one reading note for every role and provider (`context::READING_NOTE`): search first and read the parts needed with line ranges, whole files when small, coupled or needed for structure; no several large files in one command, small `rg -C`, diffs instead of reprinting, no re-reading unchanged files still in context; never less understanding before a change. It replaces the investigation's own sentence about large files. To validate it in the next ordinary run (from the Codex rollouts and Claude transcripts, against the 50 Codex sessions measured before it), check four things: command outputs near the ~41k-character cap and outputs printing several files become rarer; fewer overlapping reads of the same file; member input tokens per turn fall for comparable work; and missed-context findings, failed tasks and corrective turns do not rise.

v12 (ADR 0062, 2026-12-08): a team member (`org:` step) starts every turn in a fresh session, never a resumed one.
- `previous_turns` is Core's record of its earlier turns on the task: commands with their results, files, and its own
  text marked unverified. It is rendered as its own section, at most 6 KiB.
- `references` is the text of the code its supervisor named in the directive's `refs`. Core reads it from the
  workspace, redacted, at most 24 KiB.
- Both are kept out of the JSON block.
- Workflows and the operator's own assignments still resume their session.

A finding's `severity` is optional (2026-12-08): one without it, or sent as `unspecified`, is stored and shown as
`unspecified` (migration 0015 widens the `findings` table's CHECK), never as an invented rating. Its one-line statement,
`title`, is required; a finding that gives it as `"finding"` instead is read as its title, and one without a statement
is refused naming the finding (`finding 2 has no "title"`). An unknown severity is refused naming the values.

v13 (ADR 0063): the fixed text (report format, reading and waiting notes, project instructions) comes first and
`# This task` starts the task's state, so consecutive fresh sessions share a cacheable prefix.
`organization.context_file` names `.switchyard/context.md`, the shared context in full; long entries of
`shared_context` are then index lines pointing to it. `organization.knowledge_file` names `.switchyard/knowledge.md`,
what earlier teams in the project decided and found. A resumed session whose last turn read 100k tokens or more in
one request is not resumed: the new one gets `previous_turns` instead.

## Guarantees

- **No agent output authorizes anything.** Reports become messages. Findings and proposals wait for
  the operator. Only `tasks.complete` completes a task, and only `tasks.decide_proposal` creates a
  subtask (as a draft). Tool calls still go through the M4 policies; the task context grants no
  permissions.
- **Review sessions cannot change files.** The system policy denies every file mutation in a
  `review` session, and rules cannot change that. Shell commands always ask. The workspace is
  fingerprinted (full `lstat` scan) before and after the review; a difference forces the verdict to
  `blocked` and adds a high-severity finding. An approved command still runs with the user's
  permissions; this is not a sandbox.
- **Dependencies are acyclic and enforced.** Every change is checked for cycles in the same
  transaction; readiness is derived; only Core's own `dependencies:` blocks lift automatically.
- **Durable and replayable.** Every change is a transaction with its `task.*` events. The reactor
  resumes from the lowest `last_event_seq` of active assignments after a restart, and each reaction
  advances that mark atomically, so replay never applies anything twice. Sessions that did not
  survive a restart are failed by session reconciliation, and the reactor then fails their
  assignments.
- **One task per workspace.** Two tasks never write in the same worktree at the same time.

## Known limitations

- **Final message size.** Switchyard journals at most 64 KiB of each agent message. A report placed
  after a longer final message is lost; the turn is recorded as unusable, with that reason, and the
  assignment stays open.
- **Agents can ignore the format.** The report block is a request, not something Switchyard can
  enforce. A turn without a valid report is recorded as unusable, and the operator can answer with a
  note or cancel the assignment.
- **Approved review commands run with your permissions.** A review session blocks file changes
  through tools, but every shell command you approve runs as your user. It can change files or
  reach the network like any other command.
- **The workspace scan covers the workspace only.** The before/after fingerprint detects changes
  inside the worktree. It does not detect side effects elsewhere: other directories, the network,
  processes, or the Git index and refs, which live in the project's repository. An approved
  `git commit` in a review session is therefore not detected. Every final review report (verdict
  or blocker) and every end of a review session is checked.
- **One task per workspace.** Open assignments of only one task may use a workspace at a time.
- **A session end fails the work.** If an implementation's session ends without a report (an
  operator stop, a crash, a Core shutdown or restart), the task becomes `failed` and the operator
  retries it. `tasks.fail` does not apply to `ready` or `assigned` tasks; cancel those instead.
- **Reactor errors.** A failed reaction is retried a few times. If it still fails, the event is
  processed again only at the next Core start, and the task stays in progress until then.
- **Note delivery.** A note sent to a running agent is marked delivered when Core hands it to the
  session; that mark is not journaled. If the current turn ends with a final report, the session
  is stopped and the queued note is not processed.
- **Report parsing.** The block ends at the first closing fence, so a JSON string that contains
  three backticks is rejected. If the final message is truncated, an earlier quoted block can be
  parsed instead; it is still only a claim.
- **No automatic scheduling or merging.** Ready tasks are not started automatically, and workspace
  branches are never merged; the operator assigns work and integrates branches.

Review access and the policies are not an OS sandbox, and agent reports are never trusted
instructions.

## What is intentionally absent

- No swarms, no recursive spawning, and no agent-to-agent assignment. (Inside an agent organization,
  M8.3, supervisors delegate within Core-enforced limits instead; see `organizations.md` and ADR 0035.)
- No automatic merge or integration of workspace branches, and no automatic approval or completion.
- No shared writable workspaces.
- No automatic decomposition: proposals need the operator.
- No scheduling or queueing of ready tasks: assignments are started by the operator.

## Code

- `crates/switchyard-tasks`: pure domain code (state machine, graph, report parser, context renderer).
- `crates/switchyard-storage/src/tasks.rs`: rows and guarded updates.
- `migrations/0005_tasks.sql`: schema.
- `crates/switchyard-core/src/tasks/`: `TaskService` (`mod.rs`), assignments (`assign.rs`) and the
  reactor (`reactor.rs`).
- `crates/switchyard-policy`: `RequestScope.review_session`.
- `apps/desktop/src/features/tasks/`: the Tasks view.
- Tests: `crates/switchyard-core/tests/tasks.rs` (fake agents, `[fake:report:HEX]` scenarios in
  `src/bin/fake_support/report.rs`); `tests/real_tasks.rs` (opt-in, uses model quota).
