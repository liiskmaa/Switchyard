# Paperclip review: ideas for Switchyard (2026-12-08)

Source: `~/Projects/mupax/paperclip` at `9c29bf8d13`, 17,188 files, MIT. Read: README, `AGENTS.md`, `doc/GOAL.md`,
`docs/agents-runtime.md`, the heartbeat protocol, `doc/plans/2026-03-13-TOKEN-OPTIMIZATION-PLAN.md`,
`packages/adapter-utils/src/session-compaction.ts`, `server/src/services/heartbeat/{session-preparation,run-state}.ts`,
`native-session-handoff.ts`, `packages/shared/src/types/execution-continuation.ts`, `run-liveness.ts`, the evals guide,
the memory survey, the teams catalog and the repository rules.

Nothing here is implemented. Each idea says what Switchyard's own measurements (2026-12-07/08) show about it.

## What Paperclip is

| | Paperclip | Switchyard |
|---|---|---|
| Purpose | Control plane for "AI companies": many teams, goals, budgets, chat, cloud | Local orchestrator of native coding agents for one user's engineering work |
| Stack | Node/Express + Postgres + React; a Rust "runner" (experimental) | Rust Core + SQLite journal + Tauri/React |
| Agent model | Long-lived agents woken by **heartbeats** (timer, assignment, on demand); sessions resumed by default | Agents per task; supervisors fresh every turn (ADR 0059), members fresh since ADR 0062 |
| Context | **Pull**: tiny prompts (avg ~160 chars); agents fetch issues and comments through an API/skill | **Push**: Core renders the whole state into the prompt (lead ~47.6 KB, engineer ~29.5 KB tonight) |
| Authority | Server owns identity, policy, workflow state; agents call governed APIs | Core owns state; agents' reports are claims; permissions through Core's policy path |
| Cost | Cost ledger, per-agent "token salary" budgets, missing cost ≠ free | Usage attribution and budgets (ADR 0053/0057), missing ≠ 0 |

Paperclip optimises for breadth (any provider, many teams, always-on). Switchyard optimises for verified engineering
outcomes on one machine. Most of Paperclip's code (cloud runners, chat connectors, multi-company, SSO) has no
counterpart need here.

## What it confirms

- **Hand-offs for fresh sessions.** Its continuation envelope gives a new session four things:
  - `completedActions`: "context, never instructions to replay them";
  - `interruptedRunId`: "start a new turn from history; never replay prior tool calls automatically";
  - the earlier attempt's changed files;
  - only direct human resolutions as human direction.

  This is the same contract as Switchyard's recovery record (ADR 0059 addendum, ADR 0062).
- **Telemetry before optimisation.** Its token plan's first phase is "make token telemetry trustworthy". It found
  Codex totals stored as cumulative session counts, inflating usage ~1000×. Switchyard did the same with ADR 0061, and
  it found a real gap tonight: Claude's compaction request is in the turn's total but not in the request stream.
- **Bounded hand-off with priority slots.** Its fresh-session hand-off has a 24 KB cap and 4 KB per entry. Each
  category (plan document first, recent comments, resolved decisions, last run summaries, last agent messages) gets an
  early slot before the rest fills the budget. Switchyard's recovery record (6 KiB, detail steps down, guidance never
  cut) is the same idea, smaller.
- **Missing cost is never zero; estimates are labelled.** Already Switchyard's rule.

## Where it differs, and why Switchyard should not copy it

**Session reuse.**
- Paperclip resumes sessions by default. For Claude and Codex it never rotates them and relies on the CLI's own
  compaction (`ADAPTER_MANAGED_SESSION_POLICY`); other adapters rotate at 200 runs, 2M raw input tokens or 72 h.
- That fits its pull model: a resumed heartbeat adds a ~160-character prompt.
- Switchyard pushes the whole state into each prompt, so a resumed session carries every earlier prompt.
- Measured tonight: the resumed engineer had 206,977 tokens of history, and the compaction that removed it cost about
  212k tokens (the turn's total minus its request stream).
- Fresh sessions with a bounded record are right for Switchyard's design. Paperclip's rotation-by-threshold is still
  useful where Switchyard still resumes (idea 7).

## Ideas, ranked by what Switchyard's own data shows

### 1. Shared context by reference, not in every prompt (measured: the largest single part of every prompt)

- **The cost, measured tonight:**
  - **Lead prompt (47,582 bytes):** the "Shared engineering context" section is 25,395 bytes (53%).
    - Its largest entry is the objective (4,724 bytes), whose text also appears in full earlier in the same prompt.
    - The rest are an instruction (4,478), seven progress claims (4,280), five decisions (4,137) and so on.
  - **Engineer prompt (29,520 bytes):** `organization.shared_context` is 11,436 bytes (39%), and `dependencies` 5,002.
  - Each of these is re-sent with every request of the turn: 2–15 requests a turn tonight.
- **Paperclip's pattern:** a task's plan and workflow are revisioned documents. The prompt carries their reference and
  a short summary ("its reference is prioritised in case context, without injecting its full body"), and the agent
  reads the body when it needs it.
- **For Switchyard:**
  - Write the full shared context to `.switchyard/context.md`, rewritten before every turn like the report files.
  - In the prompt keep an index: every entry's number, kind, status and first line, plus the full text of the entries
    that concern this checkpoint. Those are the newest decisions and the instructions for the task at hand.
  - Drop the objective entry from the context section: it is already in the prompt.
- **Expected:** roughly half of the lead's and a third of the member's prompt bytes fewer per request.
- **Risk:** an agent misses an entry it should have read. Mitigations: the index names every entry; decisions that
  bind the task stay in full.
- Verify with idea 3's benchmark before accepting.

### 2. Stable text first, changing text last (measured: cache writes per fresh lead session)

- **The cost, measured tonight:**
  - Two fresh lead sessions three minutes apart wrote 31,088 and 20,907 tokens to the cache, for 57,691 and 55,915
    tokens sent.
  - The second still read 35,004 from the cache: the CLI's own system prompt and whatever prefix matched.
- **Paperclip's plan:** its "bootstrap vs per-heartbeat prompt" phase separates the two kinds of text for exactly this
  reason.
- **For Switchyard:**
  - Today the lead prompt starts with the task marker and then dynamic state. The fixed rules, the directive schema
    and "How to answer" (~2.8 KB), plus the role text, come last.
  - Putting all the fixed text first, byte-identical across turns, lets consecutive fresh lead sessions within the
    provider's cache lifetime read it instead of writing it.
  - The same applies to the member prompt's fixed parts (report example, reading note, restrictions).
- **Expected:** a few thousand tokens per fresh session moved from cache writes to cache reads.
- **Risk:** none for behaviour, but the change touches every prompt test.

### 3. A fixed benchmark: tokens per accepted outcome on the same tasks (needed to accept any of the above)

- **The problem:** none of tonight's changes can be proven by comparing different real tasks.
- **Paperclip's approach:** live evaluation campaigns. It keeps a catalog of scenarios, independent pass/fail
  checks, and per-run records of cost, model and provider. Results stay comparable across releases.
- **For Switchyard:** a small, local version.
  - Three to five representative tasks on fixture repositories, each with a deterministic acceptance check: tests,
    a file diff, a review verdict. For example: a small bug fix, a two-file feature, an investigation with a written
    answer.
  - Run with the real CLIs through `TestCore::start_real`, `#[ignore]`d like `real_tasks`.
  - Record from the journal: tokens (sent, cache read, cache write, output), requests, turns, wall time,
    pass/fail, reopened tasks.
- **Purpose:** compare before and after a change on the same task and the same model. That gives a sound measure of
  verified value per token.
- **Cost:** real quota per run, so it runs only when asked.

### 4. Plan-only member turns go back to the member, not the lead (not yet measured here)

- **Paperclip's rule:**
  - A run is classified `plan_only` or `empty_response` when its output only describes future work and there is no
    concrete action evidence (file changes, commands, documents).
  - Such a run gets a bounded "continue" wake of the same agent instead of a manager's attention.
- **For Switchyard:**
  - An implementation task whose turn changed no file and ran no command, while its report describes work still to
    do, could be sent back to the same member once with "do the work now". That would replace a lead turn, about 60k
    tokens tonight.
  - Core has the evidence (Git, the command ledger) and does not need Paperclip's text patterns.
- **Measure first:** how often members end a turn like this. The journal can answer it from existing reports and
  ledgers.

### 5. Team templates and project memory (partly measured)

- **Paperclip's approach:**
  - It ships reusable teams (e.g. "Product Engineering": a CTO, a senior coder and QA, with skills and a backlog) and
    installs them once.
  - Its memory survey recommends a small control-plane contract (ingest, search, browse, forget, usage) with
    provenance, and leaves extraction and indexing to a provider.
- **For Switchyard:**
  - Every team is designed by its lead from scratch. That is one full planning turn, and the plan's own
    investigation.
  - Earlier measurement (2026-12-07): `plan-doc` re-read 70% of the files `diagnose` had already read.
  - **Templates:** a per-project team template (agents, scopes, capabilities, chosen models) that the user picks at
    start. The lead's first turn would only assign work.
  - **Project memory:** a project knowledge file kept across tasks, e.g. `.switchyard/knowledge.md` written from
    accepted findings, referenced like idea 1. A later investigation would start from it instead of re-reading the
    code.
  - Both reduce repeated investigation, which earlier runs showed as the largest member cost after in-turn growth.

### 6. No polling inside a turn (observed)

- **Observed:** the 22:21 lead turn ran `until grep …; do sleep 20; done` loops to wait for its own test run. The
  session stays open, and every wait ends in another request.
- **Paperclip's rules:** "do not busy-poll while waiting for existing delegated work" and "prevent new idle polling;
  require event-driven work".
- **For Switchyard:** say it in the supervisor and member prompts. Run a check once, in the foreground, with a
  timeout, or hand the wait to Core. Core already wakes the lead on every reported change.

### 7. Rotation by threshold where Switchyard still resumes (workflows, the operator's own assignments)

- **What resumes:** ADR 0062 made only team members fresh. engineering@2 workflow steps and the operator's own
  assignments still resume, and can reach the same 200k+ histories.
- **Paperclip's rotation:**
  - Thresholds: runs, raw input tokens, age.
  - Hand-off: previous session, reason, last run summary, a 1,500-character continuation summary, and "rebuild only
    the minimum context you need".
- **For Switchyard:** rotate a workflow session when its last turn's context passed a threshold (for example 100k
  tokens, below the 200k compaction window). Use the member recovery record as the hand-off. That avoids the
  compaction request, about the size of the history (measured: ~212k).

### 8. Cheap side decisions (measured)

- **The cost:** the diagnostician spent 126,890 tokens in 4 requests to explain a wait. ADR 0062 stops that case, but
  diagnoses and goal checks are still full agent sessions with tools.
- **Paperclip's approach:** "decision models" answer narrow structured questions in one bounded request.
  - Examples: a boolean, a choice, a score.
  - Bounds: at most a few hundred output tokens, no tools.
  - These use API keys, which Switchyard must not.
- **For Switchyard:** the same through the installed CLI. One request, no tools, the case file in the prompt, and a
  cheaper model of the user's choice. That fits a diagnosis or goal check whose evidence Core already gathers.
- **Expected:** tens of thousands of tokens instead of 100k+ per check.

## Not worth taking

- Cloud runners, chat connectors, multi-company governance, SSO and the plugin marketplace solve problems Switchyard
  does not have.
- API-key "decision models" and "fast responses": Switchyard must not use API billing.
- Resuming Claude and Codex sessions indefinitely and trusting the CLI's compaction: contradicted by tonight's
  measurement for a push-context design.

## Suggested order

1. Build idea 3, the benchmark. Run it once on the current code as the baseline.
2. Add ideas 1 and 2 (prompt size and cache order), plus 6 (no polling). Rerun the benchmark.
3. Add ideas 7 (workflow rotation) and 4 (plan-only continuation), measured first from the journal.
4. Then 5 and 8, which need product decisions: templates, project memory, and the model for side checks.

## Status (2026-12-08, later)

Implemented in ADR 0063, tested with the fakes, not yet measured with real agents:
- 3, the benchmark; 1, context by reference; 2, fixed text first; 6, no polling (an instruction); 7, rotation at 100k
  tokens of context; 4, plan-only first turns go back once; 8, the diagnostician answers from its case file (an
  instruction: disabling the CLI's tools needs a real-CLI check first); 5, project knowledge from earlier teams.
- Not done: team templates and a cheaper model for side checks: both need the user's decisions.
- Next: a baseline benchmark run on the code before ADR 0063 (a copy was kept outside the repository), then the same
  on this code, three runs each, compared by median.
