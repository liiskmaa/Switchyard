//! What a supervision turn that ended without an accepted directive had done
//! (ADR 0059 addendum, 2026-12-07): rebuilt by Core from its own journal (the
//! command ledger and the turn's messages) and shown to the next fresh session,
//! so it continues the work instead of redoing it. Never stored: the checkpoint
//! keeps only which session it was ([`super::CheckpointItem::Unfinished`]).
//!
//! The record is facts about what ran, not about what is true: a completed
//! command proves it ran and how it exited, not that its purpose was met, and a
//! call without a recorded end may have run partly or fully. The turn's own text
//! is the supervisor's unverified note. Nothing here is rerun or applied.

use std::collections::BTreeMap;

use serde_json::Value;

/// Unfinished turns a checkpoint keeps (newest); older ones are counted.
pub const MAX_UNFINISHED: usize = 3;
/// The whole recovery section, in bytes, however many turns it covers.
pub const RECOVERY_BUDGET: usize = 6 * 1024;
/// Commands listed; the rest are counted.
const MAX_COMMANDS: usize = 24;
/// File entries listed per kind; the rest are counted.
const MAX_FILES: usize = 30;

/// How a call ended, as Core recorded it. Never inferred from its start alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CallState {
    /// Started, and no end was recorded before the session ended: it may have
    /// run partly or fully; its side effects are unknown.
    Unfinished,
    /// Its end was recorded as failed, or it exited non-zero.
    Failed,
    /// Denied, or stopped before it ran.
    NotRun,
    /// Its end was recorded, without a failure or a non-zero exit code.
    Completed,
}

impl CallState {
    /// From the command ledger's status (ADR 0051) and exit code.
    pub fn of(status: &str, exit_code: Option<i64>) -> Self {
        match status {
            "succeeded" if exit_code.is_some_and(|c| c != 0) => Self::Failed,
            "succeeded" => Self::Completed,
            "failed" => Self::Failed,
            "rejected" => Self::NotRun,
            // `unfinished`, or `running` in a session that is gone.
            _ => Self::Unfinished,
        }
    }
}

/// What a call did to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileOp {
    Read,
    Searched,
    Changed,
}

impl FileOp {
    fn verb(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Searched => "search",
            Self::Changed => "change",
        }
    }
}

/// One tool call of the turn, from the command ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    /// The tool's name as the provider reported it.
    pub tool: String,
    /// A shell command's command line.
    pub command: Option<String>,
    pub state: CallState,
    pub exit_code: Option<i64>,
    pub duration_ms: Option<u64>,
    /// The end of its output as Core stored it (redacted): stderr when the
    /// provider separates it and the call failed, else the output.
    pub output: Option<String>,
    /// Core stored only part of the output (its bound).
    pub output_partial: bool,
    /// The files it read, searched or changed (workspace-relative where inside it).
    pub files: Vec<(FileOp, String)>,
}

/// One supervision turn that ended without an accepted directive.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UnfinishedTurn {
    /// Why it ended (Core's words).
    pub why: String,
    /// Its calls, oldest first.
    pub calls: Vec<Call>,
    /// What the supervisor wrote in the turn (redacted), oldest first.
    pub text: Option<String>,
    /// The journal kept only part of that text.
    pub text_cut: bool,
    /// The provider reports no exit codes (Gemini): a missing one means nothing.
    pub no_exit_codes: bool,
}

/// The files a tool call names, by what it did to them. Provider-neutral: Claude's
/// `file_path`/`path`/`notebook_path`, Codex's patch `changes[].path`, ACP's
/// `locations[].path`; searches by their pattern.
fn is_search(t: &str) -> bool {
    ["grep", "glob", "search", "find", "list"].iter().any(|k| t.contains(k)) || t == "ls"
}

/// Whether a tool (not a shell command) changes files: write, edit, patch and the like.
pub fn changes_files(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    !is_search(&t)
        && ["write", "edit", "patch", "replace", "delete", "move", "create"].iter().any(|k| t.contains(k))
}

pub fn file_ops(tool: &str, input: &Value, workspace: &str) -> Vec<(FileOp, String)> {
    let t = tool.to_ascii_lowercase();
    let op = if is_search(&t) {
        FileOp::Searched
    } else if changes_files(&t) {
        FileOp::Changed
    } else if t.contains("read") || t == "view" {
        FileOp::Read
    } else {
        return Vec::new();
    };
    let base = format!("{}/", workspace.trim_end_matches('/'));
    let rel = |p: &str| p.strip_prefix(&base).unwrap_or(p).to_owned();
    let mut paths: Vec<String> =
        ["file_path", "path", "notebook_path"].iter().filter_map(|k| input[*k].as_str()).map(rel).collect();
    for list in ["locations", "changes"] {
        if let Some(a) = input[list].as_array() {
            paths.extend(a.iter().filter_map(|l| l["path"].as_str()).map(rel));
        }
    }
    if op == FileOp::Searched {
        let pattern = input["pattern"].as_str().or_else(|| input["query"].as_str());
        let place = paths.first().cloned().unwrap_or_else(|| ".".into());
        return match pattern {
            Some(p) => vec![(op, format!("\"{}\" in {place}", one_line(p, 80)))],
            None => vec![(op, place)],
        };
    }
    if op == FileOp::Read
        && let Some(o) = input["offset"].as_u64()
    {
        let range = match input["limit"].as_u64() {
            Some(l) if l > 0 => format!(":{o}-{}", o + l - 1),
            _ => format!(":{o}-"),
        };
        return paths.into_iter().map(|p| (op, format!("{p}{range}"))).collect();
    }
    paths.into_iter().map(|p| (op, p)).collect()
}

/// How much of each part is shown; tightened until the section fits.
#[derive(Clone, Copy)]
struct Detail {
    tail_failed: usize,
    tail_completed: usize,
    text: usize,
    commands: usize,
    files: usize,
}

const DETAILS: [Detail; 5] = [
    Detail { tail_failed: 600, tail_completed: 240, text: 1500, commands: MAX_COMMANDS, files: MAX_FILES },
    Detail { tail_failed: 300, tail_completed: 120, text: 800, commands: MAX_COMMANDS, files: MAX_FILES },
    Detail { tail_failed: 160, tail_completed: 0, text: 600, commands: 16, files: 20 },
    Detail { tail_failed: 0, tail_completed: 0, text: 400, commands: 10, files: 12 },
    Detail { tail_failed: 0, tail_completed: 0, text: 200, commands: 6, files: 8 },
];

/// One command, merged over the turns: the latest run's result, with a count.
struct Merged {
    command: String,
    state: CallState,
    exit_code: Option<i64>,
    duration_ms: Option<u64>,
    output: Option<String>,
    output_partial: bool,
    runs: usize,
    first: usize,
}

/// Who the record is for: the supervisor whose turn ended without an accepted
/// directive, or a team member starting a fresh session on a task it worked on
/// before (its earlier turns there, whatever their outcome).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    Supervisor,
    Member,
}

/// The recovery section for a supervisor's unfinished `turns` (oldest first;
/// `earlier` older ones were dropped from the checkpoint). At most
/// [`RECOVERY_BUDGET`] bytes.
pub fn render(turns: &[UnfinishedTurn], earlier: usize) -> String {
    render_for(turns, earlier, Audience::Supervisor)
}

/// [`render`] for `audience`. At most [`RECOVERY_BUDGET`] bytes.
pub fn render_for(turns: &[UnfinishedTurn], earlier: usize, audience: Audience) -> String {
    for d in DETAILS {
        let s = render_with(turns, earlier, d, audience);
        if s.len() <= RECOVERY_BUDGET {
            return s;
        }
    }
    // Still too long (very long command lines): cut the record, never the
    // closing guidance, on a character boundary.
    let s = render_with(turns, earlier, DETAILS[DETAILS.len() - 1], audience);
    let tail_at = s.rfind("  Continue from here.").unwrap_or(s.len());
    let (body, guidance) = s.split_at(tail_at);
    let note = "  [record cut at Switchyard's bound]\n";
    let mut end = RECOVERY_BUDGET.saturating_sub(note.len() + guidance.len()).min(body.len());
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    let body = &body[..end];
    let body = &body[..body.rfind('\n').map_or(0, |i| i + 1)];
    format!("{body}{note}{guidance}")
}

fn render_with(turns: &[UnfinishedTurn], earlier: usize, d: Detail, audience: Audience) -> String {
    // Shell commands by command line; the latest run decides what is shown.
    let mut commands: BTreeMap<String, Merged> = BTreeMap::new();
    // Files and other tools by (what, which); the latest call's state.
    let mut files: BTreeMap<(FileOp, String), (CallState, usize)> = BTreeMap::new();
    let mut others: BTreeMap<String, (CallState, usize, usize)> = BTreeMap::new();
    let mut order = 0;
    for t in turns {
        for c in &t.calls {
            order += 1;
            if let Some(cmd) = &c.command {
                let m = commands.entry(cmd.clone()).or_insert_with(|| Merged {
                    command: cmd.clone(),
                    state: c.state,
                    exit_code: None,
                    duration_ms: None,
                    output: None,
                    output_partial: false,
                    runs: 0,
                    first: order,
                });
                m.runs += 1;
                m.state = c.state;
                m.exit_code = c.exit_code;
                m.duration_ms = c.duration_ms;
                m.output = c.output.clone();
                m.output_partial = c.output_partial;
                continue;
            }
            if c.files.is_empty() {
                let e = others.entry(c.tool.clone()).or_insert((c.state, 0, order));
                e.0 = c.state;
                e.1 += 1;
                continue;
            }
            for (op, path) in &c.files {
                let e = files.entry((*op, path.clone())).or_insert((c.state, order));
                e.0 = c.state;
            }
        }
    }
    let no_exit_codes = turns.iter().any(|t| t.no_exit_codes);
    let mut p = String::new();
    let n = turns.len() + earlier;
    let mut whys: Vec<String> = Vec::new();
    for t in turns {
        if !whys.contains(&t.why) {
            whys.push(t.why.clone());
        }
    }
    const FACTS: &str = "facts about what ran, not about what is true: a command that completed proves only \
                         that it ran and how it exited, not that its purpose was met";
    match audience {
        Audience::Supervisor => p.push_str(&format!(
            "Your previous {} ended before Switchyard accepted a directive from {} ({}). Nothing from {} was \
             applied. This is Switchyard's record of what {} did, rebuilt from its journal ({FACTS}).",
            if n == 1 { "supervision turn".to_owned() } else { format!("{n} supervision turns") },
            if n == 1 { "it" } else { "them" },
            whys.join("; "),
            if n == 1 { "it" } else { "them" },
            if n == 1 { "it" } else { "they" },
        )),
        Audience::Member => p.push_str(&format!(
            "You worked on this task before, in {} that ended ({}). This is Switchyard's record of what you did \
             there, rebuilt from its journal ({FACTS}). The files you changed are in the workspace as you left \
             them: check `git status` and `git diff` instead of redoing the work.",
            if n == 1 { "an earlier turn".to_owned() } else { format!("{n} earlier turns") },
            whys.join("; "),
        )),
    }
    if earlier > 0 {
        p.push_str(&format!(" The {earlier} oldest of them are not shown in detail."));
    }
    p.push('\n');

    let mut merged: Vec<&Merged> = commands.values().collect();
    merged.sort_by_key(|m| (m.state, m.first));
    if !merged.is_empty() {
        p.push_str("  Commands (each listed once, with its latest run):\n");
        let mut shown = 0;
        for m in &merged {
            if shown == d.commands {
                break;
            }
            shown += 1;
            p.push_str(&command_line(m, no_exit_codes, d));
        }
        if merged.len() > shown {
            p.push_str(&format!("  - {} more commands not listed\n", merged.len() - shown));
        }
    }

    let mut by_state: BTreeMap<CallState, Vec<(FileOp, &str, usize)>> = BTreeMap::new();
    for ((op, path), (state, at)) in &files {
        by_state.entry(*state).or_default().push((*op, path.as_str(), *at));
    }
    for (state, mut list) in by_state {
        list.sort_by_key(|(op, _, at)| (*op, *at));
        match state {
            CallState::Completed => {
                for (op, label) in [
                    (FileOp::Read, "Files read"),
                    (FileOp::Searched, "Searched"),
                    (FileOp::Changed, "Files changed"),
                ] {
                    let names: Vec<&str> =
                        list.iter().filter(|(o, ..)| *o == op).map(|(_, p, _)| *p).collect();
                    push_names(&mut p, label, &names, d.files);
                }
            }
            other => {
                let names: Vec<String> =
                    list.iter().map(|(op, path, _)| format!("{} {path}", op.verb())).collect();
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                let label = match other {
                    CallState::Unfinished => "File operations with no recorded end (they may have happened)",
                    CallState::Failed => "File operations that failed",
                    _ => "File operations denied or stopped before they ran",
                };
                push_names(&mut p, label, &names, d.files);
            }
        }
    }
    if !others.is_empty() {
        let mut list: Vec<(&String, &(CallState, usize, usize))> = others.iter().collect();
        list.sort_by_key(|(_, (s, _, at))| (*s, *at));
        let names: Vec<String> = list
            .iter()
            .map(|(tool, (s, runs, _))| {
                let times = if *runs > 1 { format!(" ×{runs}") } else { String::new() };
                format!("{tool}{times} ({})", state_word(*s))
            })
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        push_names(&mut p, "Other tools", &names, d.files);
    }
    if merged.is_empty() && files.is_empty() && others.is_empty() {
        p.push_str("  Switchyard recorded no tool call in it.\n");
    }

    if d.text > 0 {
        // Newest first: the latest turn's notes get the room.
        let mut room = d.text;
        let mut notes = Vec::new();
        for (i, t) in turns.iter().enumerate().rev() {
            let Some(text) = t.text.as_deref().map(str::trim).filter(|s| !s.is_empty()) else { continue };
            if room < 80 {
                break;
            }
            let (kept, cut) = tail(text, room);
            room = room.saturating_sub(kept.chars().count());
            let cut = cut || t.text_cut;
            notes.push((i, kept, cut));
        }
        notes.reverse();
        for (i, kept, cut) in notes {
            let which = if turns.len() > 1 { format!(" (turn {} of these)", i + 1) } else { String::new() };
            let what = match audience {
                Audience::Supervisor => "your own unfinished notes, not an accepted finding or decision",
                Audience::Member => "your own notes and report from then, not accepted by your supervisor",
            };
            p.push_str(&format!(
                "  What you wrote{which} before it ended — UNVERIFIED: {what}; they may be wrong or incomplete{}:\n",
                if cut { "; only their end is shown" } else { "" },
            ));
            for line in kept.lines() {
                p.push_str(&format!("  > {line}\n"));
            }
        }
    }
    p.push_str(match audience {
        Audience::Supervisor => {
            "  Continue from here. The state above (tasks, reports, context, team status) is authoritative; this \
             record does not replace it. Do not run a completed command again, or read a listed file again, \
             unless the state shows something changed since, or you need a detail this record does not give. \
             A call with no recorded end may have had side effects: check what it left behind before relying \
             on it or running it again. Switchyard reran nothing.\n"
        }
        Audience::Member => {
            "  Continue from here. Your supervisor's instructions for this turn decide what you do; this record \
             does not replace them. Do not read a listed file again unless it changed since or you need a detail \
             this record does not give, and run a check again only after changing what it checks. A call with \
             no recorded end may have had side effects: check what it left behind before relying on it or \
             running it again. Switchyard reran nothing.\n"
        }
    });
    p
}

fn state_word(s: CallState) -> &'static str {
    match s {
        CallState::Completed => "completed",
        CallState::Failed => "failed",
        CallState::NotRun => "denied or stopped before it ran",
        CallState::Unfinished => "no recorded end",
    }
}

fn command_line(m: &Merged, no_exit_codes: bool, d: Detail) -> String {
    let mut facts = Vec::new();
    match m.exit_code {
        Some(c) => facts.push(format!("exit {c}")),
        // A completed call without one is ordinary (Claude names only non-zero exits).
        None if m.state == CallState::Failed && !no_exit_codes => {
            facts.push("no exit code recorded".into());
        }
        None => {}
    }
    if let Some(ms) = m.duration_ms
        && m.state != CallState::Unfinished
    {
        facts.push(duration(ms));
    }
    if m.runs > 1 {
        facts.push(format!("run {} times", m.runs));
    }
    let head = match m.state {
        CallState::Completed => "completed",
        CallState::Failed => "FAILED",
        CallState::NotRun => "not run (denied or stopped before it ran)",
        CallState::Unfinished => {
            "NO RECORDED END (interrupted: it may have run partly or fully; side effects unknown)"
        }
    };
    let facts = if facts.is_empty() { String::new() } else { format!(" ({})", facts.join(", ")) };
    let mut s = format!("  - {head}: `{}`{facts}\n", one_line(&m.command, 300));
    let max = match m.state {
        CallState::Failed => d.tail_failed,
        CallState::Completed => d.tail_completed,
        _ => 0,
    };
    if max > 0
        && let Some(out) = m.output.as_deref().map(str::trim_end).filter(|o| !o.trim().is_empty())
    {
        let (kept, cut) = tail(out, max);
        let partial = if m.output_partial { ", Switchyard stored only part of it" } else { "" };
        s.push_str(&format!("    output{}{partial}:\n", if cut { " (its end)" } else { "" }));
        for line in kept.lines() {
            s.push_str(&format!("    | {line}\n"));
        }
    }
    s
}

fn push_names(p: &mut String, label: &str, names: &[&str], max: usize) {
    if names.is_empty() {
        return;
    }
    let shown: Vec<&str> = names.iter().take(max).copied().collect();
    let more = names.len() - shown.len();
    let more = if more > 0 { format!(" (and {more} more)") } else { String::new() };
    p.push_str(&format!("  {label}: {}{more}\n", shown.join(", ")));
}

/// The last `max` characters of `text`, from a line start when one is near; and
/// whether anything was cut.
fn tail(text: &str, max: usize) -> (String, bool) {
    let count = text.chars().count();
    if count <= max {
        return (text.to_owned(), false);
    }
    let t: String = text.chars().skip(count - max).collect();
    let t = match t.find('\n') {
        Some(i) if i < max / 4 => t[i + 1..].to_owned(),
        _ => t,
    };
    (t, true)
}

fn one_line(s: &str, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut cut: String = flat.chars().take(max).collect();
    cut.push('…');
    cut
}

fn duration(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0 => format!("{ms} ms"),
        1..60 => format!("{s}s"),
        60..3600 => format!("{}m {}s", s / 60, s % 60),
        _ => format!("{}h {}m", s / 3600, (s % 3600) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shell(cmd: &str, state: CallState, exit: Option<i64>, out: Option<&str>) -> Call {
        Call {
            tool: "Bash".into(),
            command: Some(cmd.into()),
            state,
            exit_code: exit,
            duration_ms: Some(1500),
            output: out.map(str::to_owned),
            output_partial: false,
            files: Vec::new(),
        }
    }

    fn file(tool: &str, op: FileOp, path: &str, state: CallState) -> Call {
        Call {
            tool: tool.into(),
            command: None,
            state,
            exit_code: None,
            duration_ms: None,
            output: None,
            output_partial: false,
            files: vec![(op, path.into())],
        }
    }

    #[test]
    fn states_come_from_the_recorded_end_never_from_the_start() {
        assert_eq!(CallState::of("succeeded", Some(0)), CallState::Completed);
        assert_eq!(CallState::of("succeeded", None), CallState::Completed);
        assert_eq!(CallState::of("succeeded", Some(2)), CallState::Failed);
        assert_eq!(CallState::of("failed", None), CallState::Failed);
        assert_eq!(CallState::of("rejected", None), CallState::NotRun);
        assert_eq!(CallState::of("unfinished", None), CallState::Unfinished);
        assert_eq!(CallState::of("running", None), CallState::Unfinished);
    }

    #[test]
    fn every_kind_of_call_is_shown_for_what_it_is() {
        let turn = UnfinishedTurn {
            why: "paused by the user".into(),
            calls: vec![
                shell("cargo test -p a", CallState::Completed, Some(0), Some("test result: ok. 40 passed")),
                shell("cargo test -p b", CallState::Failed, Some(101), Some("thread panicked at BAD-77")),
                shell("cargo build", CallState::Completed, None, None),
                shell("rm -rf target/x", CallState::NotRun, None, None),
                shell("cargo clippy --all-targets", CallState::Unfinished, None, None),
                file("Read", FileOp::Read, "src/lib.rs", CallState::Completed),
                file("Write", FileOp::Changed, "notes.md", CallState::NotRun),
                file("Edit", FileOp::Changed, "src/x.rs", CallState::Unfinished),
                file("Read", FileOp::Read, "src/missing.rs", CallState::Failed),
                file("Grep", FileOp::Searched, "\"panic\" in src", CallState::Completed),
                Call { files: Vec::new(), ..file("WebFetch", FileOp::Read, "", CallState::Completed) },
            ],
            text: Some("Tests a pass; LEAD-NOTE-1: b fails on a real bug.".into()),
            text_cut: false,
            no_exit_codes: false,
        };
        let s = render(&[turn], 0);
        assert!(s.contains("paused by the user") && s.contains("Nothing from it was applied"), "{s}");
        assert!(s.contains("- completed: `cargo test -p a` (exit 0, 1s)"), "{s}");
        assert!(s.contains("| test result: ok. 40 passed"), "{s}");
        assert!(
            s.contains("- FAILED: `cargo test -p b` (exit 101, 1s)")
                && s.contains("| thread panicked at BAD-77")
        );
        assert!(s.contains("- completed: `cargo build` (1s)"), "{s}");
        assert!(s.contains("not run (denied or stopped before it ran): `rm -rf target/x`"), "{s}");
        assert!(s.contains("NO RECORDED END (interrupted: it may have run partly or fully; side effects unknown): `cargo clippy --all-targets`"), "{s}");
        // An unfinished command shows no duration: none was recorded.
        assert!(!s.contains("`cargo clippy --all-targets` ("), "{s}");
        assert!(s.contains("Files read: src/lib.rs"), "{s}");
        assert!(s.contains("Searched: \"panic\" in src"), "{s}");
        assert!(
            s.contains("File operations with no recorded end (they may have happened): change src/x.rs"),
            "{s}"
        );
        assert!(s.contains("File operations that failed: read src/missing.rs"), "{s}");
        assert!(s.contains("denied or stopped before they ran: change notes.md"), "{s}");
        assert!(s.contains("Other tools: WebFetch (completed)"), "{s}");
        assert!(s.contains("UNVERIFIED") && s.contains("> Tests a pass; LEAD-NOTE-1"), "{s}");
        assert!(s.contains("Switchyard reran nothing") && s.contains("authoritative"), "{s}");
        // Unfinished first, then failed, then not run, then completed.
        let at = |k: &str| s.find(k).unwrap();
        assert!(at("cargo clippy") < at("cargo test -p b") && at("cargo test -p b") < at("cargo test -p a"));
    }

    #[test]
    fn repeated_commands_and_files_are_listed_once_with_the_latest_result() {
        let a = UnfinishedTurn {
            why: "the supervisor's session ended (failed)".into(),
            calls: vec![
                shell("cargo test", CallState::Failed, Some(1), Some("FIRST-RUN")),
                file("Read", FileOp::Read, "README.md", CallState::Completed),
                file("Read", FileOp::Read, "README.md", CallState::Completed),
            ],
            ..UnfinishedTurn::default()
        };
        let b = UnfinishedTurn {
            why: "paused by the user".into(),
            calls: vec![
                shell("cargo test", CallState::Completed, Some(0), Some("SECOND-RUN")),
                file("Read", FileOp::Read, "README.md", CallState::Completed),
            ],
            ..UnfinishedTurn::default()
        };
        let s = render(&[a, b], 0);
        assert_eq!(s.matches("`cargo test`").count(), 1, "{s}");
        assert!(
            s.contains("- completed: `cargo test` (exit 0, 1s, run 2 times)") && s.contains("SECOND-RUN"),
            "{s}"
        );
        assert!(!s.contains("FIRST-RUN"), "{s}");
        assert_eq!(s.matches("README.md").count(), 1, "{s}");
        assert!(
            s.contains("previous 2 supervision turns")
                && s.contains("(the supervisor's session ended (failed); paused by the user)"),
            "{s}"
        );
        let same = |why: &str| UnfinishedTurn { why: why.into(), ..UnfinishedTurn::default() };
        assert!(render(&[same("ended"), same("ended")], 0).contains("from them (ended)."));
    }

    #[test]
    fn a_missing_exit_code_is_named_only_where_it_means_something() {
        let calls = vec![
            shell("ls", CallState::Completed, None, None),
            Call { tool: "Bash".into(), ..shell("broken", CallState::Failed, None, None) },
        ];
        let turn = UnfinishedTurn { why: "x".into(), calls, ..UnfinishedTurn::default() };
        let s = render(std::slice::from_ref(&turn), 0);
        assert!(
            s.contains("- completed: `ls` (1s)")
                && s.contains("- FAILED: `broken` (no exit code recorded, 1s)"),
            "{s}"
        );
        // A provider that reports no exit codes: their absence says nothing.
        let s = render(&[UnfinishedTurn { no_exit_codes: true, ..turn }], 0);
        assert!(s.contains("- FAILED: `broken` (1s)"), "{s}");
    }

    #[test]
    fn partial_output_is_labelled_and_only_its_end_shown() {
        let long = format!("{}\nEND-LINE", "x".repeat(5000));
        let mut c = shell("make", CallState::Failed, Some(2), Some(&long));
        c.output_partial = true;
        let s = render(&[UnfinishedTurn { why: "x".into(), calls: vec![c], ..UnfinishedTurn::default() }], 0);
        assert!(
            s.contains("output (its end), Switchyard stored only part of it:") && s.contains("| END-LINE"),
            "{s}"
        );
        assert!(s.len() < 2000, "{}", s.len());
    }

    #[test]
    fn the_section_stays_within_its_budget_however_much_was_done() {
        let big = |i: usize| UnfinishedTurn {
            why: format!("interruption {i}"),
            calls: (0..200)
                .map(|n| {
                    shell(
                        &format!("cmd-{i}-{n} {}", "arg ".repeat(40)),
                        CallState::Failed,
                        Some(1),
                        Some(&"e".repeat(3000)),
                    )
                })
                .chain((0..200).map(|n| {
                    file("Read", FileOp::Read, &format!("src/file-{i}-{n}.rs"), CallState::Completed)
                }))
                .collect(),
            text: Some("note ".repeat(2000)),
            text_cut: true,
            no_exit_codes: false,
        };
        for turns in [vec![big(1)], vec![big(1), big(2), big(3)]] {
            let s = render(&turns, 7);
            assert!(s.len() <= RECOVERY_BUDGET, "{}", s.len());
            assert!(s.contains("more commands not listed") || s.contains("record cut"), "{s}");
            assert!(s.trim_end().ends_with("Switchyard reran nothing."), "the guidance is never cut: {s}");
        }
        // The section never grows with the number of interruptions behind it.
        assert!(
            render(&[big(1)], 0).len() <= RECOVERY_BUDGET && render(&[big(1)], 100).len() <= RECOVERY_BUDGET
        );
    }

    #[test]
    fn notes_of_several_turns_share_the_room_newest_first() {
        let t = |why: &str, text: &str| UnfinishedTurn {
            why: why.into(),
            text: Some(text.into()),
            ..UnfinishedTurn::default()
        };
        let s = render(&[t("a", &"old ".repeat(600)), t("b", "NEWEST-NOTE")], 0);
        assert!(s.contains("(turn 2 of these)") && s.contains("> NEWEST-NOTE"), "{s}");
        assert!(s.contains("Switchyard recorded no tool call in it"), "{s}");
    }

    #[test]
    fn a_member_is_told_about_its_own_earlier_turns_and_the_workspace() {
        let turn = UnfinishedTurn {
            why: "reported".into(),
            calls: vec![shell("cargo test", CallState::Completed, Some(0), Some("ok"))],
            text: Some("REPORT-NOTE".into()),
            ..UnfinishedTurn::default()
        };
        let s = render_for(std::slice::from_ref(&turn), 0, Audience::Member);
        assert!(
            s.starts_with("You worked on this task before, in an earlier turn that ended (reported)"),
            "{s}"
        );
        assert!(
            s.contains("git diff") && s.contains("supervisor's instructions for this turn decide"),
            "{s}"
        );
        assert!(s.contains("not accepted by your supervisor") && s.contains("> REPORT-NOTE"), "{s}");
        assert!(!s.contains("directive"), "{s}");
        assert!(render(&[turn], 0).contains("Nothing from it was applied"));
    }

    #[test]
    fn file_operations_are_read_from_every_providers_input() {
        let ws = "/w/space";
        assert_eq!(
            file_ops("Read", &json!({"file_path": "/w/space/src/a.rs", "offset": 10, "limit": 5}), ws),
            vec![(FileOp::Read, "src/a.rs:10-14".to_owned())]
        );
        assert_eq!(
            file_ops("Edit", &json!({"file_path": "/w/space/b.rs"}), ws),
            vec![(FileOp::Changed, "b.rs".to_owned())]
        );
        assert_eq!(
            file_ops("apply_patch", &json!({"changes": [{"path": "/w/space/c.rs", "kind": "update"}]}), ws),
            vec![(FileOp::Changed, "c.rs".to_owned())]
        );
        assert_eq!(
            file_ops("read", &json!({"locations": [{"path": "/w/space/d.rs"}]}), ws),
            vec![(FileOp::Read, "d.rs".to_owned())]
        );
        assert_eq!(
            file_ops("Grep", &json!({"pattern": "fn main", "path": "/w/space/src"}), ws),
            vec![(FileOp::Searched, "\"fn main\" in src".to_owned())]
        );
        assert!(file_ops("Bash", &json!({"command": "cat x"}), ws).is_empty());
        assert!(file_ops("WebFetch", &json!({"url": "u"}), ws).is_empty());
    }
}

/// Measures the section for real journal extracts (JSON lines of turns), without
/// printing their content: `SWITCHYARD_RECOVERY_SAMPLE=FILE cargo test -p
/// switchyard-tasks recovery_size -- --ignored --nocapture`.
#[cfg(test)]
#[test]
#[ignore = "needs a journal extract"]
fn recovery_size_of_a_journal_extract() {
    let Ok(path) = std::env::var("SWITCHYARD_RECOVERY_SAMPLE") else { return };
    let text = std::fs::read_to_string(path).unwrap();
    let turns: Vec<UnfinishedTurn> = text
        .lines()
        .map(|l| {
            let v: Value = serde_json::from_str(l).unwrap();
            let ws = v["workspace"].as_str().unwrap_or_default();
            let calls = v["calls"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| {
                    let tool = c["tool"].as_str().unwrap_or_default().to_owned();
                    let command = c["command"].as_str().map(str::to_owned);
                    let files = if command.is_none() { file_ops(&tool, &c["input"], ws) } else { Vec::new() };
                    Call {
                        tool,
                        command,
                        state: CallState::of(
                            c["status"].as_str().unwrap_or_default(),
                            c["exit_code"].as_i64(),
                        ),
                        exit_code: c["exit_code"].as_i64(),
                        duration_ms: c["duration_ms"].as_u64(),
                        output: c["output"].as_str().map(str::to_owned),
                        output_partial: c["partial"].as_bool().unwrap_or(false),
                        files,
                    }
                })
                .collect();
            UnfinishedTurn {
                why: v["why"].as_str().unwrap_or_default().to_owned(),
                calls,
                text: v["text"].as_str().map(str::to_owned),
                text_cut: false,
                no_exit_codes: false,
            }
        })
        .collect();
    for n in 1..=turns.len() {
        let s = render(&turns[..n], 0);
        let calls: usize = turns[..n].iter().map(|t| t.calls.len()).sum();
        let text: usize = turns[..n].iter().map(|t| t.text.as_deref().map_or(0, str::len)).sum();
        println!(
            "turns {n}: {calls} calls, {text} bytes of text in the journal -> section {} bytes",
            s.len()
        );
    }
}
