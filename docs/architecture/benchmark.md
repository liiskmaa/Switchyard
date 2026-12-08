# The fixed benchmark

Changes to prompts and orchestration are judged on the same tasks, run the same way, not by comparing different
real tasks (docs/research/2026-12-08-paperclip-review.md, idea 3). The benchmark is
`crates/switchyard-core/tests/benchmark.rs`.

## Scenarios

Each is a fixture repository, an objective with acceptance criteria, and a check that Switchyard runs on the
finished workspace. Agents never see the check.

| Scenario | Work | Check |
|---|---|---|
| `bugfix` | `average([])` raises; fix it in `calc.py` | `python3 -m unittest` passes, `test_calc.py` unchanged |
| `feature` | `slugify()` in `text.py` and a `slug` command in `cli.py` | hidden cases, both CLI commands |
| `investigation` | how many tries does `fetch()` make, and which variable sets it | `docs/answer.md` says `Tries: 5`, `Variable: APP_ATTEMPTS`; no code changed |

A real team runs each one: a Claude Code lead, members the lead chooses among the real CLIs the run allows (Claude Code; Codex only with `SWITCHYARD_REAL_CODEX=1`, an untested version also with `SWITCHYARD_ALLOW_UNTESTED_CODEX=1`; every other CLI points at a path that does not exist, never at a fake), auto mode on, the project's review gate on.
The run ends when the team is done or reaches delivery; when it waits, is cancelled or times out it fails. The
harness denies any approval that still asks (releases) and answers a supervisor's question once with "decide
yourself"; both are counted.

## What is recorded

One JSON line per scenario in `target/bench/results.jsonl` (`SWITCHYARD_BENCH_OUT`):

- `label` (`SWITCHYARD_BENCH_LABEL`), the commit and whether the tree was dirty, the lead's provider and model, the real CLIs allowed (`providers`);
- `end`, `passed` and the check's `failure`;
- `measure`, from the journal over every session in the benchmark's Core: turns (failed, interrupted, without
  usage), tokens (sent, cache read, cache write, output, total), the turns' API-price estimate, requests, the
  largest request, compactions, and the tokens of sessions outside the team (goal checks, diagnoses);
- `team`, from `organizations.get`: supervision turns, agents, tasks, corrections, retries, auto-accepted tasks,
  and each member's sessions, turns and tokens;
- wall time, approvals denied, questions answered.

Absent figures stay `null`, never 0.

## Running and comparing

```sh
SWITCHYARD_REAL_CLAUDE=1 SWITCHYARD_BENCH_LABEL=baseline \
  cargo test -p switchyard-core --test benchmark -- --ignored --nocapture --test-threads=1
node scripts/bench-compare.mjs            # one table per scenario, medians per label
node scripts/bench-compare.mjs --by git   # per commit instead
```

One scenario: add its test name (`bench_bugfix`, `bench_feature`, `bench_investigation`). Real runs use model
quota with the CLIs' existing logins, so they run only when asked. Models vary from run to run: compare medians of
several runs with the same scenario and lead model (`SWITCHYARD_BENCH_LEAD_MODEL`, passed exactly).

`the_harness_measures_a_scripted_team` runs the harness on the fakes, and `the_checks_tell_a_solution_from_the_fixture`
proves that each check fails on the fixture and passes on a correct solution.
