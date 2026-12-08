//! What agents are told: a supervisor's checkpoint prompt, and the
//! organization brief added to a specialist's task context.
//!
//! Each agent gets the context of its responsibility, not every
//! conversation: a supervisor sees its scope (its agents, tasks, the reports
//! and Core's verified evidence for them) and the shared decisions; a
//! specialist sees the objective, its task, its supervisor's instructions and
//! the decisions and facts that concern it. Every entry carries its status
//! (verified, claim, proposal, decided) and its source.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Checkpoint, CheckpointItem, ContextKind, ContextStatus, OrgState, OrgTask, ROOT, WorkerOutcome};
use crate::organization::directive::MAX_DIRECTIVE_BYTES;

/// A stored entry of the shared context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextEntry {
    /// Version of the shared context: strictly increasing per organization.
    pub seq: i64,
    pub kind: ContextKind,
    pub status: ContextStatus,
    pub text: String,
    pub task: Option<String>,
    pub source: String,
    pub supersedes: Option<i64>,
}

/// Entries still in force, with superseded ones marked.
pub fn current(entries: &[ContextEntry]) -> Vec<ContextEntry> {
    let replaced: BTreeSet<i64> = entries.iter().filter_map(|e| e.supersedes).collect();
    entries
        .iter()
        .map(|e| {
            let mut e = e.clone();
            if replaced.contains(&e.seq) {
                e.status = ContextStatus::Superseded;
            }
            e
        })
        .collect()
}

fn line(e: &ContextEntry) -> String {
    let task = e.task.as_deref().map(|t| format!(" [{t}]")).unwrap_or_default();
    format!("#{} {} ({}, from {}){task}: {}", e.seq, e.kind.as_str(), e.status.as_str(), e.source, e.text)
}

/// The shared context in full, for agents to read when an index line is not
/// enough: Core writes it into the workspace's briefing folder before every
/// turn (Git ignores it).
pub const CONTEXT_FILE: &str = ".switchyard/context.md";
/// An entry longer than this is shown as its start and a pointer to
/// [`CONTEXT_FILE`], unless it concerns the turn's own work.
pub const INDEX_CHARS: usize = 200;
/// The newest decisions every prompt shows in full.
pub const FULL_DECISIONS: usize = 5;

/// An entry as an index line: in full when short, else its start and where
/// the rest is.
fn index_line(e: &ContextEntry) -> String {
    if e.text.chars().count() <= INDEX_CHARS {
        return line(e);
    }
    let head: String = e.text.chars().take(INDEX_CHARS).collect();
    let cut =
        ContextEntry { text: format!("{}… [full text: {CONTEXT_FILE}]", head.trim_end()), ..e.clone() };
    line(&cut)
}

/// The lines of `shown` (newest first): in full for entries `full` keeps and
/// the newest [`FULL_DECISIONS`] decisions; the rest as index lines.
fn by_reference(shown: &[ContextEntry], full: impl Fn(&ContextEntry) -> bool) -> Vec<String> {
    let decisions: BTreeSet<i64> = shown
        .iter()
        .filter(|e| e.kind == ContextKind::Decision)
        .take(FULL_DECISIONS)
        .map(|e| e.seq)
        .collect();
    shown
        .iter()
        .map(|e| if full(e) || decisions.contains(&e.seq) { line(e) } else { index_line(e) })
        .collect()
}

/// What earlier teams in the project decided and found (ADR 0063), for a new
/// team to read before investigating again: derived from their shared context
/// before every turn, never stored a second time.
pub const KNOWLEDGE_FILE: &str = ".switchyard/knowledge.md";
/// Earlier teams [`knowledge_file`] reads, newest first.
pub const KNOWLEDGE_TEAMS: u32 = 5;
/// Bytes of [`KNOWLEDGE_FILE`] at most; older entries are left out first.
pub const MAX_KNOWLEDGE_BYTES: usize = 16 * 1024;
const KNOWLEDGE_ENTRY_CHARS: usize = 600;

/// An ended team of the same project, for [`knowledge_file`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EarlierTeam {
    pub title: String,
    /// `done` or `cancelled`.
    pub status: String,
    pub entries: Vec<ContextEntry>,
}

/// The content of [`KNOWLEDGE_FILE`] and how many entries it holds, from the
/// newest teams first: their decisions, findings and risks still in force
/// (progress, instructions and Core's observations are about their own run).
/// `None` when there is nothing to tell.
pub fn knowledge_file(teams: &[EarlierTeam]) -> Option<(String, usize)> {
    let mut s = String::from(
        "<!-- Written by Switchyard before every turn: changes to this file are not kept. -->\n\
         # What earlier teams in this project decided and found\n\n\
         Each entry is as the team recorded it: verified = checked by Switchyard at the time, claim = stated by an \
         agent, decided = decided by its supervisor. The code may have changed since: check an entry against the \
         code before relying on it.\n",
    );
    let mut count = 0;
    for team in teams {
        let mut section = format!("\n## {} ({})\n", team.title, team.status);
        let mut n = 0;
        for e in current(&team.entries).iter().rev().filter(|e| {
            e.status != ContextStatus::Superseded
                && matches!(e.kind, ContextKind::Decision | ContextKind::Finding | ContextKind::Risk)
        }) {
            let text: String = e.text.chars().take(KNOWLEDGE_ENTRY_CHARS).collect();
            let cut = if text.len() < e.text.len() { "…" } else { "" };
            let line = format!("- {} ({}): {}{cut}\n", e.kind.as_str(), e.status.as_str(), text.trim_end());
            if s.len() + section.len() + line.len() > MAX_KNOWLEDGE_BYTES {
                break;
            }
            section.push_str(&line);
            n += 1;
        }
        if n > 0 {
            s.push_str(&section);
            count += n;
        }
        if s.len() >= MAX_KNOWLEDGE_BYTES - 256 {
            break;
        }
    }
    (count > 0).then_some((s, count))
}

/// The content of [`CONTEXT_FILE`]: every entry in force, newest first.
pub fn context_file(entries: &[ContextEntry]) -> String {
    let mut s = String::from(
        "<!-- Written by Switchyard before every turn: changes to this file are not kept. -->\n\
         # Shared engineering context\n\n\
         Newest first. verified = checked by Switchyard, claim = stated by an agent, proposal, decided = decided by a \
         supervisor. Replaced entries are left out.\n\n",
    );
    for e in current(entries).iter().rev().filter(|e| e.status != ContextStatus::Superseded) {
        s.push_str(&format!("- {}\n", line(e)));
    }
    s
}

/// The tasks under `root` (inclusive), depth first.
fn subtree<'a>(state: &'a OrgState, root: &str) -> Vec<&'a OrgTask> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_owned()];
    while let Some(k) = stack.pop() {
        if let Some(t) = state.task(&k) {
            out.push(t);
            let kids: Vec<String> = state.children(&k).map(|c| c.key.clone()).collect();
            stack.extend(kids.into_iter().rev());
        }
    }
    out
}

/// The keys of the tasks under `root` (inclusive), depth first: a
/// supervisor's scope.
pub fn scope_tasks(state: &OrgState, root: &str) -> Vec<String> {
    subtree(state, root).into_iter().map(|t| t.key.clone()).collect()
}

fn ancestors(state: &OrgState, task: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = state.task(task).and_then(|t| t.parent.clone());
    while let Some(k) = cur {
        cur = state.task(&k).and_then(|t| t.parent.clone());
        out.push(k);
        if out.len() > state.tasks.len() {
            break;
        }
    }
    out
}

/// The marker line fakes and tests use to find a supervision turn's task.
pub fn supervisor_marker(task_id: &str, agent: &str) -> String {
    let j = json!({ "version": 1, "role": "supervise", "task_id": task_id, "agent": agent });
    format!(
        "SWITCHYARD TASK CONTEXT (organization)\n```json\n{}\n```",
        serde_json::to_string_pretty(&j).unwrap_or_default()
    )
}

fn outcome_text(o: &WorkerOutcome) -> String {
    match o {
        WorkerOutcome::Delivered { summary } => format!("reported its work: {summary}"),
        WorkerOutcome::Reviewed { result, summary } => format!("reviewed ({}): {summary}", result.as_str()),
        WorkerOutcome::Challenge { summary, details } => format!(
            "challenges its instructions: {summary}{}",
            details.as_deref().map(|d| format!(" — evidence: {d}")).unwrap_or_default()
        ),
        WorkerOutcome::Blocker { summary } => format!("is blocked: {summary}"),
        WorkerOutcome::Question { summary } => format!("asks: {summary}"),
        WorkerOutcome::Failed { reason } => format!("ended without a usable result: {reason}"),
        WorkerOutcome::TurnFailed { reason, .. } => format!("could not run: {reason}"),
        WorkerOutcome::Interrupted { reason } => format!("was interrupted: {reason}"),
    }
}

/// The prompt of one supervision turn. `available` lists the providers and
/// models Core can run, with their capability facts (one line each).
/// `objective_file` is set when Core wrote [`OBJECTIVE_FILE`] for this turn.
pub fn render_supervisor(
    state: &OrgState,
    checkpoint: &Checkpoint,
    entries: &[ContextEntry],
    available: &[String],
    objective_file: Option<&str>,
    project_instructions: &[String],
    reports: &super::digest::Reports,
) -> String {
    use super::digest::{MIN_BRIEF, REPORTS_BUDGET, ReportState, render_brief, report_file, report_state};
    let me = state.agent(&checkpoint.supervisor);
    let task = state.task(&checkpoint.task);
    let root = state.task(ROOT);
    let mut p = String::new();
    p.push_str(&supervisor_marker(
        &task.and_then(|t| t.task_id).map(|i| i.to_string()).unwrap_or_default(),
        &checkpoint.supervisor,
    ));
    p.push_str("\n\nYou are a supervisor in an engineering organization coordinated by Switchyard.\n");
    if let Some(a) = me {
        p.push_str(&format!(
            "You are \"{}\" (key {}), responsible for: {}\nYou report to: {}.\n",
            a.title,
            a.key,
            a.responsibility,
            a.reports_to
                .as_deref()
                .and_then(|r| state.agent(r))
                .map_or_else(|| "the user".to_owned(), |b| format!("{} (key {})", b.title, b.key)),
        ));
    }
    if let Some(f) = objective_file {
        p.push_str(&format!(
            "\nThe objective in full, as the user wrote it, is in `{f}` in the workspace (read the parts your \
             scope needs). Every agent can read it: in task descriptions, name the sections that apply instead of \
             copying them. Switchyard rewrites it before every turn; it is not part of the change.\n"
        ));
    }
    p.push_str(&crate::context::instructions_note(project_instructions, None));
    if reports.knowledge > 0 {
        p.push_str(&format!(
            "\nEarlier teams in this project left {} decisions, findings and risks in `{KNOWLEDGE_FILE}`. Read it \
             before you plan an investigation: what they established may make it smaller or unnecessary. Each entry \
             may be outdated; check it against the code before relying on it.\n",
            reports.knowledge
        ));
    }
    if reports.review_required {
        p.push_str(
            "\n## Before delivery\nThis project requires an independent review of the final content. Switchyard \
             refuses \"done\" until a review task, owned by a specialist who did not do the work and depending on \
             all other work, has approved the content as it is now (an approval of an earlier version does not \
             count). Plan that review task together with the work, and say \"done\" only after it approved.\n",
        );
    }
    p.push_str(&format!(
        "\n## How to answer\nYou may read the workspace to check the work; do not change files (this session \
         is read-only) and do not start sub-agents yourself. Do not poll or sleep inside your turn (no `sleep` \
         loops, no waiting for a process): run a check once, in the foreground with a time limit; Switchyard starts \
         your next turn when a member reports or something changes. End your final message with exactly one block \
         (at most {MAX_DIRECTIVE_BYTES} bytes of JSON); put at most a few lines before it, since Switchyard keeps \
         at most 64 KB of a message and a longer one loses the block's end:\n\
```switchyard-org\n\
{{\"summary\": \"what you decided and why\",\n\
 \"agents\": [{{\"key\": \"docs\", \"title\": \"Documentation specialist\", \"kind\": \"specialist\", \"reports_to\": \"{me}\",\n\
   \"responsibility\": \"...\", \"scope\": [\"docs/\"], \"capabilities\": [\"documentation\"], \"provider\": \"optional\", \"model\": \"optional\"}}],\n\
 \"tasks\": [{{\"key\": \"write-docs\", \"title\": \"...\", \"description\": \"...\", \"work\": \"documentation\", \"owner\": \"docs\",\n\
   \"scope\": [\"docs/\"], \"acceptance\": [\"...\"], \"depends_on\": [\"other-task-key\"], \"continues\": \"task-key it finishes or fixes\",\n\
   \"refs\": [\"src/file.rs:120-180\"], \"auto_accept\": false}}],\n\
 \"assessments\": [{{\"task\": \"key\", \"verdict\": \"accept|correct|reassign|cancel\", \"instructions\": \"...\", \"to\": \"agent key\", \"evidence\": \"...\",\n\
   \"refs\": [\"src/file.rs:120-180\"]}}],\n\
 \"context\": [{{\"kind\": \"decision|finding|risk|progress\", \"text\": \"...\", \"status\": \"claim|proposal, or decided for a decision\", \"supersedes\": 12}}],\n\
 \"escalate\": {{\"to\": \"supervisor|user\", \"question\": \"...\"}},\n\
 \"interventions\": [{{\"kind\": \"retry\", \"task\": \"key\", \"reason\": \"...\", \"evidence\": \"...\"}}],\n\
 \"done\": false}}\n\
```\n\
Work kinds: implementation, investigation, documentation, testing, review (owned by a specialist), and \
coordination (owned by a supervisor who reports to you; it breaks that part down itself). Omit what you do not \
need. \"refs\" (on a task, or on a correct or reassign assessment) names the code its owner needs that you \
already found: files or \"path:FROM-TO\" line ranges, at most 8. Switchyard puts their text in the owner's \
context, so it does not search for it; name only what the work needs. For a small, well-specified \
implementation, documentation, testing or investigation task whose acceptance criteria its owner can check by \
running commands, \"auto_accept\": true lets Switchyard accept a clean report without a turn of yours: a complete \
report that claims every criterion met, nothing changed outside the task's scope, and commands run with none \
failed or unfinished in Switchyard's record. Anything else comes to you as usual; the objective passes the \
review gate if the project requires one, and the user's delivery approval. A review task starts only after the other open work in its area is finished, so to have a fix reviewed \
again, add the fix and assess the review \"correct\". Resolve ordinary engineering decisions yourself; escalate only what is consequential or unresolved. \
Stay on the objective: your first plan is the agreed scope. After it, every new implementation or coordination \
task must name in \"continues\" the agreed task it finishes or fixes; one that continues none is new scope, and \
it waits for the user's approval before anything starts (investigation, documentation, testing and review do not \
need it). Do not grow the work beyond the objective's acceptance criteria. \
When the objective's criteria are met, say \"done\": true. \
To run a task in your scope once more past its correction limit, or on a provider Switchyard marked out, ask the \
user with an intervention of kind \"retry\": it runs only if the user approves it. Switchyard interrupts a turn \
that keeps failing the same command with nothing changed, and the user may interrupt, cancel or reassign work; \
you review interrupted work like any report. \
The directive does not grant permissions: every tool request still goes through Switchyard's policies, and \
only the user approves delivery.",
        me = checkpoint.supervisor,
    ));
    p.push_str("\n## Providers and models Switchyard can run\n");
    for a in available {
        p.push_str(&format!("- {a}\n"));
    }
    // Everything above is the same on every turn of this supervisor (ADR 0063):
    // consecutive fresh sessions read it from the provider's cache instead of
    // writing it again. Everything below is this turn's state.
    p.push_str(
        "\n# This turn\nThe state below is current as of this turn; it replaces anything you may remember.\n",
    );
    if let Some(t) = task {
        p.push_str(&format!("\n## Your scope: {} (task key {})\n", t.title, t.key));
        if let Some(d) = &t.description {
            p.push_str(&format!("{d}\n"));
        }
        for c in &t.acceptance {
            p.push_str(&format!("- done when: {c}\n"));
        }
    }
    if let Some(r) = root
        && checkpoint.task != ROOT
    {
        p.push_str(&format!("\n## The overall objective\n{}\n", r.title));
        for c in &r.acceptance {
            p.push_str(&format!("- done when: {c}\n"));
        }
    }
    p.push_str("\n## Your organization (you and the agents reporting to you)\n");
    for a in state.agents.iter().filter(|a| state.in_subtree(&a.key, &checkpoint.supervisor)) {
        p.push_str(&format!(
            "- {} (key {}, {}, reports to {}): {}; scope {}; {} {}; {}\n",
            a.title,
            a.key,
            a.kind.as_str(),
            a.reports_to.as_deref().unwrap_or("the user"),
            a.responsibility,
            if a.scope.is_empty() { "the whole workspace".to_owned() } else { a.scope.join(", ") },
            a.provider,
            a.model.as_deref().unwrap_or("(CLI default model)"),
            a.status.as_str(),
        ));
    }
    if !state.unavailable.is_empty() {
        p.push_str("\n## Providers that are out\nTheir turns failed before doing anything; Switchyard starts no work on them and does not choose them for new agents. Work for a provider that is back at a known time (a usage limit's reset) waits and runs again then by itself; give it to an agent on another provider only if it should not wait.\n");
        for (provider, o) in &state.unavailable {
            let waits = if o.until_ms.is_some() { " (its work waits for it)" } else { "" };
            p.push_str(&format!("- {provider}: {}{waits}\n", o.reason));
        }
    }
    if state.turns_since_progress > 2 {
        p.push_str(&format!(
            "\nNote: {} supervision turns in a row accepted no work. Focus on finishing the objective.\n",
            state.turns_since_progress
        ));
    }
    p.push_str("\n## Tasks in your scope\n");
    for t in subtree(state, &checkpoint.task) {
        let turn = match report_state(state, &t.key) {
            ReportState::NotStarted => String::new(),
            r => format!(", last turn: {}", r.as_str()),
        };
        p.push_str(&format!(
            "- {} (key {}, {}, owner {}, {}{turn}{}{}){}\n",
            t.title,
            t.key,
            t.work.as_str(),
            t.owner,
            t.state.as_str(),
            if t.depends_on.is_empty() {
                String::new()
            } else {
                format!(", after {}", t.depends_on.join(", "))
            },
            if t.corrections > 0 { format!(", {} corrections", t.corrections) } else { String::new() },
            t.summary.as_deref().map(|s| format!(": {s}")).unwrap_or_default(),
        ));
    }
    // ADR 0054: the team's picture, before the items to decide on.
    if let Some(team) = &reports.team {
        p.push_str(team);
    }
    p.push_str("\n## What needs your attention now\n");
    let reported = checkpoint.items.iter().filter(|i| matches!(i, CheckpointItem::Reported { .. })).count();
    let brief_budget = (REPORTS_BUDGET / reported.max(1)).max(MIN_BRIEF);
    // All unfinished turns are one section (deduplicated across them), at the first.
    let mut recovered = false;
    for item in &checkpoint.items {
        let text = match item {
            CheckpointItem::Unfinished { .. } if recovered => continue,
            CheckpointItem::Unfinished { why, .. } => {
                recovered = true;
                match &reports.recovery {
                    Some(section) => section.trim_end().to_owned(),
                    None => format!(
                        "Your previous supervision turn ended before Switchyard accepted a directive from it \
                         ({why}); nothing from it was applied. Switchyard could not read its record of that \
                         turn: check the workspace before relying on anything it may have done."
                    ),
                }
            }
            CheckpointItem::Plan => {
                "Break your scope down: decide which agents you need (only what the work requires; a small \
                 change may need one specialist) and give each task an owner, a scope and acceptance criteria."
                    .to_owned()
            }
            CheckpointItem::Reported { task, outcome, evidence } => {
                let who = state.task(task).map(|t| t.owner.clone()).unwrap_or_default();
                let mut s = format!("Task {task}: {who} {}", outcome_text(outcome));
                if let Some(d) = reports.digests.get(task) {
                    let file = report_file(task);
                    s.push_str(&render_brief(d, brief_budget, reports.files.then_some(file.as_str())));
                } else if !evidence.changed_files.is_empty() {
                    s.push_str(&format!(
                        "\n  Verified by Switchyard (Git): files changed in the workspace: {}",
                        evidence.changed_files.join(", ")
                    ));
                }
                if !evidence.outside_scope.is_empty() {
                    s.push_str(&format!(
                        "\n  Verified by Switchyard: OUTSIDE the task's scope: {}",
                        evidence.outside_scope.join(", ")
                    ));
                }
                s.push_str(
                    "\n  Evaluate it against its acceptance criteria and the evidence (read the files), not \
                     the report alone, then accept, correct, reassign or cancel it. Switchyard's record of the \
                     member's commands (exit codes, the end of failed output) is verified: do not run its builds, \
                     lints or tests again to confirm them. Run a check yourself only when that record is missing, a \
                     command failed or has no recorded end, or the files changed after it ran, and then only the \
                     narrowest command that answers your question.",
                );
                s
            }
            CheckpointItem::Observed { task, text } => {
                format!("Task {task}: Switchyard observed that {text}, and interrupted that turn. Decide how to continue.")
            }
            CheckpointItem::Escalated { from, question } => format!("{from} escalates to you: {question}"),
            CheckpointItem::Answer { text, question } => match question {
                Some(q) => format!("You asked the user: {q}\n  The user answered: {text}"),
                None => format!("The user answered your escalation: {text}"),
            },
            CheckpointItem::Rejected { error, directive } => match directive {
                Some(block) => format!(
                    "Your directive from the previous turn was REJECTED and nothing in it was applied: no agent, \
                     task, assessment, context entry, escalation or intervention in it exists. Rejected because: \
                     {error}.\n  This is the rejected directive as you sent it:\n  ```json\n{block}\n  ```\n  It \
                     holds the results of that turn's work. Unless the state above contradicts it, send it again \
                     with only what the error names corrected; do not repeat the investigation, review or checks \
                     that led to it. Your earlier accepted directives still stand: the agents and tasks listed above \
                     exist already, so do not send them again."
                ),
                None => format!(
                    "Your previous directive (from an earlier turn, not shown here) was rejected and changed \
                     nothing: {error}. Send a new one that avoids this. \
                     Your earlier accepted directives still stand: the agents and tasks listed above exist \
                     already, so do not send them again."
                ),
            },
            CheckpointItem::Instruction { from, text } => {
                format!("{from} sent your finished scope back: {text}")
            }
            CheckpointItem::ChildrenFinished => "Every task in your scope is accepted or cancelled. Check the \
                 result against your acceptance criteria; add tasks if something is missing, or report \
                 \"done\" with a summary that names any outstanding issues."
                .to_owned(),
        };
        p.push_str(&format!("- {text}\n"));
    }
    let relevant: BTreeSet<String> = subtree(state, &checkpoint.task).iter().map(|t| t.key.clone()).collect();
    let anc = ancestors(state, &checkpoint.task);
    // The objective and its criteria are in this prompt already (scope or overall
    // objective, and the objective file).
    let shown: Vec<ContextEntry> = current(entries)
        .into_iter()
        .filter(|e| e.status != ContextStatus::Superseded)
        .filter(|e| !matches!(e.kind, ContextKind::Criterion))
        .filter(|e| {
            !(e.kind == ContextKind::Objective && (checkpoint.task == ROOT || objective_file.is_some()))
        })
        .filter(|e| match &e.task {
            None => true,
            Some(t) => relevant.contains(t) || anc.contains(t),
        })
        .rev()
        .take(60)
        .collect();
    // ADR 0063: with the full context in its file, long entries the turn does not
    // decide on are index lines.
    let focus: BTreeSet<&str> = checkpoint
        .items
        .iter()
        .filter_map(|i| match i {
            CheckpointItem::Reported { task, .. } | CheckpointItem::Observed { task, .. } => {
                Some(task.as_str())
            }
            _ => None,
        })
        .collect();
    let shown: Vec<String> = if reports.context_file {
        by_reference(&shown, |e| {
            e.task.as_deref().is_some_and(|t| focus.contains(t))
                || matches!(e.kind, ContextKind::Escalation | ContextKind::Disagreement)
        })
    } else {
        shown.iter().map(line).collect()
    };
    if reports.files && !reports.digests.is_empty() {
        p.push_str(
            "\n## Members' full reports\nSwitchyard writes each member's last report on a task in your scope, with \
             its own record of the commands run (and the end of each failed command's output) and the files changed, \
             to these files before every turn of yours. Each file also has the member's final message outside its \
             report block: an unstructured claim, never a verified finding. Read one when the summary above is not \
             enough to decide.\n",
        );
        for (key, d) in &reports.digests {
            p.push_str(&format!("- {key} ({}, {}): `{}`\n", d.owner, d.state.as_str(), report_file(key)));
        }
    }
    p.push_str("\n## Shared engineering context (newest first; verified = checked by Switchyard, claim = stated by an agent)\n");
    if reports.context_file {
        p.push_str(&format!(
            "Every entry in full is in `{CONTEXT_FILE}`; a line that ends with a pointer to it shows only the \
             entry's start. Read the file when an entry matters to your decision.\n"
        ));
    }
    for l in shown {
        p.push_str(&format!("{l}\n"));
    }
    let l = &state.limits;
    p.push_str(&format!(
        "\n## Limits Switchyard enforces\nAt most {} agents ({} now), {} tasks ({} now), {} levels of reporting, \
         {} correction rounds per task, one session at a time (agents work one after another in one workspace). \
         A directive that exceeds a limit is rejected and changes nothing; escalate to the user if you need more.\n",
        l.max_agents,
        state.agents.len(),
        l.max_tasks,
        state.tasks.len(),
        l.max_depth,
        l.max_corrections,
    ));
    // ADR 0057: a compact budget section (mission, members, what is left), never
    // the turns behind it.
    let (total, members) = match &reports.usage {
        Some(b) => (&b.total, b.members.as_slice()),
        None => (&state.usage, &[][..]),
    };
    p.push('\n');
    p.push_str(&crate::usage::budget_summary(
        total,
        members,
        l.max_tokens,
        l.max_cost_usd,
        super::BUDGET_WARN_PERCENT,
        state.spent_budget().is_some(),
    ));
    p
}

/// The organization part of a specialist's task context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrgBrief {
    pub objective: String,
    pub your_role: String,
    pub responsibility: String,
    /// Workspace-relative paths this task may change (empty: no file changes expected).
    pub scope: Vec<String>,
    pub supervisor: String,
    /// The supervisor's instructions for this turn (decided).
    #[serde(default)]
    pub instructions: Vec<String>,
    /// Decisions, facts and risks that concern this task, each labelled.
    #[serde(default)]
    pub shared_context: Vec<String>,
    /// Workspace-relative path of the objective as the user wrote it
    /// ([`OBJECTIVE_FILE`]), when Core wrote it for this turn (context v5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective_file: Option<String>,
    /// Workspace-relative path of the shared context in full ([`CONTEXT_FILE`]),
    /// when Core wrote it for this turn: long `shared_context` entries are then
    /// index lines (context v13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_file: Option<String>,
    /// Workspace-relative path of [`KNOWLEDGE_FILE`], when Core wrote it for
    /// this turn (context v13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_file: Option<String>,
    /// Code the supervisor named for this work (directive `refs`); Core puts
    /// their text in the context's `references` section.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
}

/// The folder Core writes into an organization's workspace. Its own
/// `.gitignore` ignores everything in it, itself included, so Git never sees
/// it: nothing in it is committed, delivered or counted as a change.
pub const BRIEFING_DIR: &str = ".switchyard";
/// The `.gitignore` Core writes into [`BRIEFING_DIR`].
pub const BRIEFING_GITIGNORE: &str = "# Written by Switchyard: this folder is not part of the project.\n*\n";
/// The objective in full, as the user wrote it, for every role to read
/// instead of the lead copying it into each task.
pub const OBJECTIVE_FILE: &str = ".switchyard/objective.md";

/// The content of [`OBJECTIVE_FILE`]; `None` when the objective has no
/// description (its title, in every prompt, is all there is).
pub fn objective_file(state: &OrgState) -> Option<String> {
    let root = state.task(ROOT)?;
    let description = root.description.as_deref().map(str::trim).filter(|d| !d.is_empty())?;
    let mut s = format!(
        "<!-- Written by Switchyard before every turn: changes to this file are not kept. -->\n# {}\n\n{description}\n",
        root.title
    );
    if !root.acceptance.is_empty() {
        s.push_str("\n## Done when\n");
        for c in &root.acceptance {
            s.push_str(&format!("- {c}\n"));
        }
    }
    Some(s)
}

/// The brief for the owner of `task`, for the turn that carries `instructions`.
pub fn worker_brief(
    state: &OrgState,
    task: &str,
    entries: &[ContextEntry],
    instructions: &[String],
) -> Option<OrgBrief> {
    let t = state.task(task)?;
    let owner = state.agent(&t.owner)?;
    let supervisor = state
        .reviewer_of(task)
        .and_then(|k| {
            state.agent(&k).map(|a| {
                format!("{} (key {}, {} {})", a.title, a.key, a.provider, a.model.as_deref().unwrap_or(""))
            })
        })
        .unwrap_or_else(|| "the user".into());
    let root = state.task(ROOT)?;
    let mut objective = root.title.clone();
    if !root.acceptance.is_empty() {
        objective.push_str(&format!(" (done when: {})", root.acceptance.join("; ")));
    }
    let shared: Vec<String> = worker_entries(state, task, entries).iter().map(line).collect();
    Some(OrgBrief {
        objective,
        your_role: format!("{} (key {})", owner.title, owner.key),
        responsibility: owner.responsibility.clone(),
        scope: if t.work.changes_files() { t.scope.clone() } else { Vec::new() },
        supervisor,
        instructions: instructions.to_vec(),
        shared_context: shared,
        objective_file: None,
        context_file: None,
        knowledge_file: None,
        refs: if t.work == super::WorkKind::Coordination { Vec::new() } else { t.refs.clone() },
    })
}

/// The `shared_context` of `task`'s brief once Core wrote [`CONTEXT_FILE`]
/// (ADR 0063): the task's own entries and the newest decisions in full, long
/// others as index lines.
pub fn worker_context_index(state: &OrgState, task: &str, entries: &[ContextEntry]) -> Vec<String> {
    by_reference(&worker_entries(state, task, entries), |e| e.task.as_deref() == Some(task))
}

/// The entries a specialist on `task` sees, newest first.
fn worker_entries(state: &OrgState, task: &str, entries: &[ContextEntry]) -> Vec<ContextEntry> {
    let anc = ancestors(state, task);
    current(entries)
        .into_iter()
        .filter(|e| e.status != ContextStatus::Superseded)
        .filter(|e| {
            matches!(
                e.kind,
                ContextKind::Decision
                    | ContextKind::Finding
                    | ContextKind::Risk
                    | ContextKind::Instruction
                    | ContextKind::Observation
            )
        })
        .filter(|e| match &e.task {
            None => true,
            Some(k) => k == task || anc.contains(k),
        })
        .filter(|e| !(e.kind == ContextKind::Instruction && e.task.as_deref() == Some(task)))
        .rev()
        .take(30)
        .collect()
}
