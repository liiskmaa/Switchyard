# 30-day pilot validation plan

**Status: prepared, not started.** The GitHub Merge-Control Assessment experiment
(`commercial-validation/`) has priority. This pilot starts only when the operator decides.

## The hypothesis

> An engineer who already uses Claude Code or Codex will hand Switchyard real tasks from their own
> backlog. They will accept the delivered changes, supervising for much less time than doing or
> babysitting the work themselves. They will keep doing it without being prompted, and will pay
> for it.

Every part of this sentence must hold. A demo that impresses, a sign-up or a compliment tests none
of it.

## Pricing hypothesis

- **€99 per month per team, for up to 3 engineers.**
- Provider and model subscriptions (Claude, ChatGPT/Codex) aren't included; the team keeps paying
  for those itself.
- **The pilot counts as commercially validated only if at least one participant explicitly agrees
  to pay €99/month, or makes a paid commitment** (a paid invoice or a signed order). Interest,
  "probably", or agreeing to a lower price doesn't count.

## Who takes part

- **Two or three engineers** who already pay for Claude Code or Codex and use it weekly. See
  [Recommended first pilot user](#recommended-first-pilot-user).
- **One repository each:** one they work in for real, but without production secrets or client
  data they can't send to the providers.
- **30 days,** starting from the day their first mission runs, not the day they install.

## What we measure

| Measure | Source | Why |
|---|---|---|
| Missions started (fixed workflow, team) | Weekly numbers | Is it used at all? |
| Missions delivered, failed, cancelled | Weekly numbers | Does it finish work? |
| **Delivery rate** = delivered ÷ started | Derived | Core reliability, as the user experienced it |
| **Delivered work still in place after 7 days** (not reverted or rewritten) | Weekly log; the user checks their branch | Was the output actually good? A merge isn't acceptance. |
| Permission requests answered, expired | Weekly numbers | Supervision load and attention |
| Interventions by the user / proposed by Switchyard; retries; teams stopped for the user | Weekly numbers | How often a human had to step in |
| Failed agent turns; tasks flagged stuck | Weekly numbers | Repeated failures and stalls |
| **Minutes spent supervising** per mission, and the user's estimate of doing it without Switchyard | Weekly log (self-reported) | The core value claim: time saved |
| **Days with activity**, and missions started without a prompt from us | Weekly numbers; check-ins | Repeat usage, the strongest behavioural signal |
| Real backlog item, or a made-up test task? | Weekly log | Toy tasks don't count toward the hypothesis |
| **Willingness to pay €99/month per team** | Day-30 interview: the offer, then a recorded answer | The commercial answer |

**Numbers come from the user's own machine:**
- they run [`weekly-metrics.sql`](weekly-metrics.sql) and send the output;
- it prints counts only, never code, commands or agent text;
- we never ask for their database or transcripts.

### Weekly numbers

```sh
sqlite3 -readonly "$HOME/Library/Application Support/Switchyard/switchyard.db" < weekly-metrics.sql
```

**What to read into them:**
- **`permission requests expired`** counts requests nobody answered in time. Many of them means
  people walk away from it.
- **`days with any activity`** counts days on which Switchyard recorded anything.

### Weekly log (five minutes, one row per mission)

| Date | Mission (short label, no client details) | Real backlog item? | Fixed / team | Outcome | Minutes supervising | Minutes it would have taken you | Delivered change still in place a week later? | What went wrong, if anything |
|---|---|---|---|---|---|---|---|---|
| | | | | delivered / failed / cancelled / waiting | | | yes / reverted / rewritten / n.a. | |

## Rhythm

| When | What |
|---|---|
| Day 0 | 30-minute setup call: install, first-run setup, one small mission done together. Record their Claude/Codex versions. Agree the weekly time. |
| Days 1–30 | They use it on their own. We fix only blockers (a bug that stops a mission, or data or security problems), each with a regression test. No feature requests are built during the pilot; they're recorded. |
| Weekly | 15-minute check-in: weekly numbers, log, the worst moment of the week. |
| Day 30 | 45-minute interview (below), then the commercial question. |

**Day-30 interview.** Ask about facts, not opinions:
- "Which missions would you have done anyway this month? How did you do the ones Switchyard didn't
  get?"
- "Show me the last delivered change. Is it still there? Did you rewrite any of it?"
- "When did you last start a mission? Why then?"
- "What did you do instead, on the days you didn't use it?"
- **The commercial question:**
  1. "To keep using Switchyard after the pilot, it costs €99 per month for your team of up to
     three engineers, not including your Claude or Codex subscriptions. Do you want to continue on
     those terms?"
  2. Then make the offer, and record the answer and the date.
  3. Asking "Would you pay?" doesn't count.

## Decision criteria (day 30)

With 2–3 users, these are thresholds for a decision, not statistics. Each says what it shows.

### Supports the hypothesis (continue)

All of:

- **At least two users started ten or more missions on real backlog items,** on at least eight
  different days. Use is repeated and real, not a trial week.
- **At least half the started missions were delivered, and at least 80% of delivered changes were
  still in place a week later.** It finishes work, and the work is good enough to keep.
- **Median supervision time is under half the user's own estimate** of doing the task without
  Switchyard. The time saving is real as the user perceives it.
- **In the last 10 days, at least two users started missions without being prompted.** It has
  become part of their routine.
- **At least one user explicitly agrees to pay €99/month per team, or makes a paid commitment**
  (a paid invoice or a signed order), not "probably". Without this, the pilot isn't commercially
  validated, whatever the usage numbers show.

### Change direction

Any of:

- **High delivery rate, but users only run small tasks they could do themselves in minutes.** The
  value is convenience, not leverage. Rethink who it is for.
- **Teams fail or are abandoned while the fixed workflow succeeds.** Narrow the product to the
  workflow.
- **Users like the supervision view, but delivered changes are often rewritten.** The problem is
  output quality, which Switchyard doesn't control.

### Rejects the hypothesis (stop or rethink)

Any of:

- **Fewer than half the users still use it in the last 10 days.**
- **Delivery rate under 30%,** or most delivered changes reverted or rewritten.
- **Supervision takes as long as doing the work.** Interventions and approvals for each mission
  approach the effort saved.
- **No user agrees to pay €99/month per team,** or makes a paid commitment.

**Baseline:** the operator's own use over the 40 days before the pilot (counted with the same
query):
- 12 missions: 1 delivered, 1 failed, 9 cancelled;
- 75 permission requests: 55 answered, 20 expired.

This was development use with many deliberate stops, not pilot conditions. Still, pilot users
should be expected to see failures, and the first week's results shouldn't be over-read either way.

## What doesn't count as validation

- Compliments, "this is cool", or a successful demo.
- Sign-ups, installs, or a call booked.
- Missions on made-up tasks, or missions we started for them.
- "I would pay for this", without a price, an offer and an answer.
- Feature requests: they show interest in a different product, not use of this one.

## Recommended first pilot user

- **Role:** a senior or staff engineer, or a technical founder, at a small team (2–20 engineers).
- **Uses an agent already:** pays for Claude Code (Pro, Max or Team) or ChatGPT/Codex, and uses it
  weekly on real work.
- **Problem:** already frustrated by babysitting agents (approving, restarting, checking what
  changed), and has a backlog of well-bounded tasks:
  - small features;
  - bug fixes with a reproduction;
  - test coverage;
  - refactors with tests.
- **Repository:** has a test suite that runs locally with one command, and they own it or may use
  it with AI tools. Not a monorepo that takes an hour to build.
- **Machine:** works on an **Intel Mac** with macOS 11 or later. Apple Silicon isn't verified and
  is excluded from the first cohort.
- **Can pay:** is the person who would pay, or can name who would.

**Not a fit for the first pilot:**
- people who don't yet use coding agents;
- teams that need GitHub pull requests or CI integration from day one;
- regulated or client-confidential codebases;
- people who will only try it once to see it.
