# ADR 0045: A watchdog for stuck work

- Status: accepted (2026-11-23)

## Context

Work got stuck in ways each needing its own fix: a question nobody saw, a team resuming into the
same wait over and over ("Resume does nothing"), a step whose agent was gone, an approval left
for an hour. The operator asked for one place that notices and deals with it.

## Decision

1. **Detection is pure** (`switchyard_tasks::watchdog::check`, configurable `Limits`): from a
   snapshot of one task's workflow or team, built by Core from its own records (status and
   reason, the open step and whether its session is alive, its last activity, the oldest pending
   approval, the open question, and the journal's resumes and the waits that followed them):
   - `resume_bounces`: two resumes in 30 minutes that went back to the same wait within 10 s;
   - `limit_reached` (addendum 2026-11-30): such bounces off a team limit only the user can raise
     (cost, tokens, supervision turns; `OrgState::spent_limit`). It has no automatic remedy:
     handing it to the lead would need a supervision turn the team does not have. The card links
     to the project's team settings. Since 2026-12-02 a spent supervision-turn budget no longer
     bounces: Resume grants a fresh batch (`OrgState::supervision_turns_granted`);
   - `orphaned_step`: an open step whose session is gone for over a minute;
   - `silent_agent`: no agent activity for 20 minutes while working (since ADR 0054: with no
     command running and no approval pending; a command running over 2 hours is `long_command`,
     the same failing command repeated with nothing changed is `repeating_command`, neither with a
     remedy; for a team, ADR 0055 interrupts a repeating command's turn and proposes interrupting a
     long or silent one to the user);
   - `approval_waiting` (10 minutes) and `question_waiting` (30 minutes).
2. **Core looks every 30 s** (`tasks/watchdog.rs`), keeps the current findings in memory
   (`watchdog.list`), and journals every change (`task.stuck_changed`, with what it did).
3. **Only safe remedies are automatic**, each once:
   - an orphaned workflow step is ended (cancelled), as a Core restart would leave it, so Resume
     runs it again;
   - a team whose resumes bounce is handed to its lead (`organization::Input::Nudge`): the
     reason becomes a verified observation and a checkpoint, unless the team waits for the user's
     answer.
   - (addendum 2026-11-30) a team idle for 48 hours (`idle_team`, `Limits::idle_team_ms`) is
     stopped as the user's Stop would: the task and its open subtasks are cancelled, its sessions
     end. Idle means waiting (for anything: the user, an approval, a limit) or with nothing
     running, measured from the team record's last change or its open step's last activity; a
     wait with a scheduled end (a provider's reset, ADR 0049) is not idle. Nothing is deleted: the
     workspace and branch stay for Start again (ADR 0047).
   Everything else is shown under **Needs you** and on Home with what helps (open the agent's
   session, ask the supervisor, stop), never a Resume that would bounce.

## Consequences

- Findings are not stored: after a restart the watchdog finds them again within one interval.
- The watchdog never stops a session, answers a permission request or approves anything.
