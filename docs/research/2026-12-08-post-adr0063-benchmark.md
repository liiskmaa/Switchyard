# Post-ADR-0063 benchmark: a directional comparison with the pre-ADR-0063 baseline

2026-12-08. One run per scenario on each side: **directional, not statistically conclusive.**

## Setup

| | Baseline (`baseline-0062`) | After (`adr0063`) |
|---|---|---|
| Code | HEAD `cf5f829` + the uncommitted work up to ADR 0062 (copy taken before ADR 0063) | HEAD `cf5f829` + all uncommitted work including ADR 0063 (context v13) |
| Working tree | dirty (uncommitted, not committed by this task) | dirty, branch `feature/m8.3-agent-organization`, 5 worktrees |
| Run at | 07:55–08:41 UTC (investigation stalled once, then rerun) | 09:32–09:38 UTC |
| CLI | Claude Code 2.1.339, subscription login (no API-key, Bedrock or Vertex variables) | same |
| Models | lead: CLI default (`claude-fable-5-2`); members: chosen by the lead | same configuration |
| Providers | Claude only; Codex and Gemini point at `/nonexistent` (installed Codex 0.174.0 is untested) | same |

Command (after):

```sh
SWITCHYARD_REAL_CLAUDE=1 SWITCHYARD_BENCH_LABEL=adr0063 \
  cargo test -p switchyard-core --test benchmark -- --ignored --nocapture --test-threads=1
```

The baseline ran the same command from the pre-ADR-0063 copy, with `SWITCHYARD_BENCH_LABEL=baseline-0062`.

Before this run, with the user's approval, the harness was changed once, without changing any scenario or metric: it now keeps
each real run's Core data directory and Core's log. Earlier, the test's temporary directory deleted them.

**Raw data**
- Result lines: `target/bench/results.jsonl` (7 lines: 4 baseline, 3 after).
- After runs' Core data (journal, workspaces): `target/bench/runs/adr0063-{bugfix,feature,investigation}-*/data/`.
- Core log: `target/bench/runs/core-1796722367480.log`.
- The CLI's own transcripts, per request, both sides:
  `~/.claude/projects/-private-var-folders-…-T-<dir>-data-workspaces-*`. The directories are:
  - baseline: `syJumv9y` bugfix, `syf9KuF3` feature, `syKYZTN4` stalled investigation, `sy4UUzOX` investigation rerun;
  - after: `sy6sY8lQ`, `sy3Ccroz`, `syHnCb0f`.
- The baseline's Core journals were deleted with their temporary directories, before the harness change.

## Results (measured)

"Journal" is the benchmark's own measure: completed turns only. "All sessions" adds a goal check still running when
the run ended. Core records a turn's usage only at its end, so that usage is missing from the journal; the CLI
transcripts have it.

| | bugfix B | bugfix A | feature B | feature A | investigation B (rerun) | investigation A |
|---|---|---|---|---|---|---|
| Hidden check | pass | pass | pass | pass | pass | pass |
| Tokens, journal | 220,943 | 235,451 | 282,228 | 343,516 | 207,490 | 240,946 |
| Tokens, all sessions | 258,793 | 235,451 | 282,228 | 343,087 | 218,788 | 240,946 |
| Team tokens (no goal check) | 220,943 | 235,451 | 231,884 | 277,996 | 207,490 | 192,092 |
| Lead tokens | 134,365 | 160,774 | 152,620 | 165,003 | 158,598 | 141,390 |
| Member tokens | 86,578 | 74,677 | 79,264 | 112,993 | 48,892 | 50,702 |
| Goal check tokens (transcript) | 37,850 (unfinished) | 0 (no request) | 50,344 | 65,091 | 11,298 (unfinished) | 48,854 |
| Cache read, journal | 152,746 | 180,558 | 214,590 | 255,913 | 153,944 | 183,023 |
| Cache write, journal | 61,235 | 48,340 | 56,618 | 72,974 | 47,253 | 50,216 |
| Output | 6,930 | 6,519 | 10,980 | 14,583 | 6,263 | 7,671 |
| Requests | 19 | 17 | 20 | 23 | 16 | 18 |
| Turns (completed) | 7 | 8 | 9 | 11 (1 interrupted) | 8 | 9 |
| Lead turns | 5 | 6 | 5 | 7 | 6 | 6 |
| Rejected directives | 2 | 3 | 1 | 3 | 3 | 3 |
| Corrections / retries | 0 / 0 | 0 / 0 | 1 / 0 | 1 / 0 | 0 / 0 | 0 / 0 |
| Auto-accepted tasks | 0 | 0 | 1 | 1 | 0 | 1 |
| Member models | Sonnet 5.5 | Sonnet 5.5 | Sonnet 5.5 | **Fable 5.2** | Sonnet 5.5 | Sonnet 5.5 |
| Wall time | 107 s | 91 s | 127 s | 157 s | 94 s | 87 s |

**Differences (after − before)**

| Scenario | Journal | All sessions | Team without goal check |
|---|---|---|---|
| bugfix | +14,508 (+6.6%) | −23,342 (−9.0%) | +14,508 (+6.6%) |
| feature | +61,288 (+21.7%) | +60,859 (+21.6%) | +46,112 (+19.9%) |
| investigation (vs rerun) | +33,456 (+16.1%) | +22,158 (+10.1%) | −15,398 (−7.4%) |

**Lead cost per lead turn:** bugfix 26.9k → 26.8k, feature 30.5k → 23.6k, investigation 26.4k → 23.6k.

**Stalls:** none after the change. One before: the first baseline investigation (below).

**Briefing files**
- Index lines pointing to `.switchyard/context.md` appeared in 19 of the after runs' transcripts.
- No agent read `context.md` or `knowledge.md`.
- Agents read `.switchyard/objective.md` three times after the change, twice before.

## What the evidence shows (interpretation)

**1. Overall: ADR 0063 shows no token saving on these three tasks.** Totals are within one or two lead turns of each
other. The direction depends on what is counted: whether the goal check is included, and when it happened to run.
Every task was completed correctly on both sides.

**2. Rejected lead directives drive the lead-turn count, on both sides.** Every after run had three rejections, the
baseline 1–3. Each is a full fresh lead session of about 14–15k tokens. The causes are identical before and after:
- the lead marks a `finding` or `progress` entry `"status": "decided"`, which only a decision may be;
- it declares the work done before the project's required independent review exists.

The extra lead turns after the change (bugfix +1, feature +2) are exactly these extra rejections. Nothing in ADR 0063
plausibly causes them, and with one run each they look like model variance. Per lead turn, cost was equal or about
11% lower after the change. That is consistent with a slightly smaller lead prompt, but one run cannot establish it.

**3. Fixed text first (idea 2): no measurable cache reuse.**
- **The cache reads:** the first request of every fresh session read the same amount from the cache before and after:
  8,261 tokens for Fable and 6,827 for Sonnet. That is the Claude CLI's own system prompt.
- **The writes:** Switchyard's prompt (about 4–9k tokens) was written to the cache again by every session on both
  sides.
- **Likely reason:** the prompt is one text block. A prefix match needs a cache breakpoint at a block boundary, and
  the CLI sets none inside a user message.
- The change caused no harm, but its expected saving did not occur through the CLI.

**4. Shared context by reference (idea 1): active, but too little to save here.**
- **Active:** index lines did appear, and no agent needed the full file.
- **Why small:** on tasks this small the shared context is a few short entries, and requests stay at 15–17k tokens.
  The lead prompt measured earlier (48 KB, half of it shared context) came from a long mission.
- **Bigger saving:** this benchmark cannot show it; it needs longer tasks.

**5. Feature run: a member turn lost to a conflict with the CLI.** ADR 0062, not ADR 0063.
- **What happened:** the member (Fable this time) edited `text.py` and `cli.py` from the code the lead had put into its
  context, without reading the files. That code arrives with the note "do not read these lines again".
- **The conflict:** Claude Code refuses an Edit on a file not read in the session. All three edits failed, Core's
  three-failure rule interrupted the turn, and it took another member turn and a lead turn to recover.
- **Model mix:** together with the lead choosing Fable instead of Sonnet for both members, this accounts for most of
  the feature run's +34k member tokens.
- **Fix:** the reference note needs to allow the read the CLI requires before an edit.

**6. Not exercised by these tasks, so not measured:**
- plan-only send-back: no first turn described the work without doing it;
- session rotation: no session resumed, because team members are always fresh;
- project knowledge: each run starts a fresh Core with no earlier teams;
- the diagnostician: no wait was diagnosed on either side;
- fresh member sessions (ADR 0062): present on both sides, so not part of the difference.

**7. Goal-check timing is noise of 0–65k tokens a run.** Whether the goal check starts, and whether it finishes before
the run ends, varies between runs. The journal misses an unfinished one entirely. It should be reported separately
from team work.

## The baseline stall (investigation, first run)

Reconstructed from the CLI transcripts; the Core journal was not kept then.
1. 07:58–07:59: the lead planned the work, and the member wrote a correct `docs/answer.md` in two turns. Its first
   report lacked a field.
2. 07:59:59: the lead's directive was rejected because a finding was marked "decided".
3. 08:00:05: its resend was rejected by the review gate.
4. 08:00:19: the lead sent a valid directive: accept the answer and add a review task.
5. **Core never applied it.** The final state has no review task, the answer task still "reported", and the team
   "running" with no reason. No lead turn ran afterwards, only a goal check at 08:29 (verdict "done"), until the
   40-minute limit.

So Core was not waiting for an agent: the lead's turn had ended, and its directive was lost between the turn's end and
the decision. Two candidate causes, unconfirmed:
- the turn-end handler returns without effect for an event at or below the team's processed sequence;
- applying the decision failed, and that failure is only logged.

The after runs passed through the same path, three rejections included, without a stall. **Cause not understood**; the
harness now keeps the journal and the log, so a repeat can be diagnosed. Under the project rule, it needs a
`team_faults` case once the cause is known.

## Limitations

- One run per scenario on each side. Model behaviour varies between identical runs: rejections 1–3, member model
  choice, goal-check timing. That variance is as large as any measured difference.
- The tasks are small. ADR 0063 targets long missions: large shared context, resumed sessions, earlier teams. None of
  them is reproduced here.
- The baseline has two investigation runs: one stalled and one passed. The comparison above uses the passed one.
- The journal measure excludes unfinished side sessions; the transcript totals are given as well.
- In the after investigation, the result line's team snapshot was taken a moment before the final `done`.

## Recommendation

**More repeated runs of the same three tasks are not worth their quota now.** About 0.7–0.8M tokens per set.
- **Why:** their difference is dominated by lead rejections and model choice, which both versions share. Idea 2 (cache
  order) is measured as ineffective through the CLI regardless of repeats.
- **Spend first on the two measured, version-independent wastes.** These are recommendations only; this task changed
  nothing.
  1. **Rejected directives:** 1–3 per run at about 15k tokens each, 10–20% of every run.
  2. **The reference note's conflict** with Claude Code's read-before-edit rule.
- **Then measure ADR 0063 where it applies:** a longer mission with a growing shared context, a resumed workflow, a
  second team in the same project. Report goal checks separately from team work.

## Rerun after the fixes (`adr0063-fixes`, 10:20–10:25 UTC)

The code is ADR 0063 plus its addendum:
- a disallowed context status is recorded as a claim instead of rejecting the directive;
- the lead is told about the required review before it plans;
- named code is read before it is edited.

Same command, label `adr0063-fixes`. Same configuration: Claude only, CLI 2.1.339, lead on the default Fable 5.2, members
chosen by the lead. One run per scenario. Data is in `target/bench/runs/adr0063-fixes-*` and
`target/bench/runs/core-1796725227543.log`; the transcript directories are `syloWeJ7` (bugfix), `sysSttXF` (feature)
and `syjaKL4P` (investigation).

All sessions, from the transcripts; "journal" in brackets is the benchmark's own measure. Lead turns are in their own
table.

| Scenario | Baseline | ADR 0063 | ADR 0063 + fixes | Fixes vs baseline |
|---|---|---|---|---|
| bugfix | 258,793 (220,943) | 235,451 (235,451) | 256,635 (221,262) | −0.8% (journal +0.1%) |
| feature | 282,228 (282,228) | 343,087 (343,516) | 163,108 (163,108) | −42.2% (journal −42.2%) |
| investigation | 218,788 (207,490) | 240,946 (240,946) | 204,736 (193,512) | −6.4% (journal −6.7%) |

| Lead turns | Baseline | ADR 0063 | ADR 0063 + fixes |
|---|---|---|---|
| bugfix | 5 | 6 | 3 |
| feature | 5 | 7 | 2 |
| investigation | 6 | 6 | 3 |

**Measured**
- All three hidden checks pass. No stall.
- No directive rejections: 0 in each run, against 1–3 in the baseline and 3 in each ADR 0063 run.
- No refused edits: 0 "file has not been read" failures.
- No context status had to be lowered: the lead sent none.
- Lead tokens dropped to 120,566 / 59,343 / 87,939, from the baseline's 134,365 / 152,620 / 158,598. That is −10%,
  −61% and −45%.
- Member tokens rose to 100,696 / 91,737 / 105,573, from 86,578 / 79,264 / 48,892:
  - **bugfix:** the member's test run created `__pycache__/` outside its scope, and the lead sent it back to delete it
    (one correction turn);
  - **investigation:** the writer's first report was refused as unusable ("missing field `severity`" in one finding),
    and the task ran again (one retry turn, about 37k tokens);
  - **feature:** the lead chose Fable instead of Sonnet for the members, and one feature task was auto-accepted.
- Cache writes fell to 41.5k / 30.1k / 41.2k, from 66.2k / 56.6k / 50.1k, because there are fewer fresh sessions. The
  first request of every session still reads only the CLI's own 8,261 / 6,827 tokens from the cache.

**Interpretation**
- Removing the rejected directives and the read-before-edit failures is what reduced lead turns and tokens. That
  matches the cause identified above, and the journals show no rejections or refusals in these runs.
- The gain is offset in bugfix and investigation by two different member wastes: the `__pycache__` correction and
  the over-strict report format. Without those two turns, both would be clearly below the baseline. That is an
  inference, not measured.
- Still one run per scenario. Feature's −42% also reflects the lead planning one fewer round. Directional only.

**Next candidates** (measured here, not changed):
1. A report with a minor schema gap (a finding without `severity`) should be accepted with a default, not discarded,
   the way context statuses are now lowered.
2. Files a check run generates (`__pycache__/`, build output) outside the scope cost a correction turn. Options: the
   project's ignore rules, or Core not counting untracked generated caches as out-of-scope changes. This needs a
   decision.
