#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The fixed benchmark (docs/research/2026-12-08-paperclip-review.md, idea 3):
//! the same small tasks, run by a real team, measured from the journal, so a
//! change to prompts or orchestration can be compared on the same task and
//! the same models instead of across different real tasks.
//!
//! Every scenario is a fixture repository, an objective, and an acceptance
//! check Switchyard runs itself after the team finished (agents never see it).
//! A run records tokens (sent, cache read, cache write, output), requests,
//! turns, compactions, supervision turns, corrections and retries, the wall
//! time and pass/fail, and appends one JSON line per scenario to
//! `target/bench/results.jsonl` (or `SWITCHYARD_BENCH_OUT`). Compare runs with
//! `node scripts/bench-compare.mjs`.
//!
//! The real scenarios use model quota with your existing CLI logins, so they
//! never run by default:
//!
//! ```sh
//! SWITCHYARD_REAL_CLAUDE=1 SWITCHYARD_BENCH_LABEL=baseline \
//!   cargo test -p switchyard-core --test benchmark -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Claude only by default; `SWITCHYARD_REAL_CODEX=1` adds Codex (an untested
//! version also needs `SWITCHYARD_ALLOW_UNTESTED_CODEX=1`). Other CLIs are off.
//! `SWITCHYARD_BENCH_LEAD_MODEL` passes a model to the lead exactly (default:
//! the CLI's own); `SWITCHYARD_BENCH_TIMEOUT_MIN` bounds one scenario (40).
//! The harness answers approvals that still ask (auto mode is on: only
//! releases such as commit or push ask) with a denial, and a supervisor's
//! question once with a fixed "decide yourself" answer; both are counted.
//! A real run keeps its Core data directory (journal, workspaces) in
//! `target/bench/runs/<label>-<scenario>-<ms>/` and Core's log in
//! `target/bench/runs/core-<ms>.log`, failed or not.
//! The non-ignored test runs the harness with the fake CLIs.

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use switchyard_client::CoreClient;
use switchyard_protocol::methods::*;
use switchyard_protocol::model::{ApprovalStatus, OrganizationInfo, RoleBinding, TaskKind};
use uuid::Uuid;

use common::{RealCli, TestCore, git_repo, run_git};

/// One benchmark task.
struct Scenario {
    name: &'static str,
    title: &'static str,
    objective: String,
    acceptance: Vec<&'static str>,
    files: Vec<(&'static str, &'static str)>,
    /// Switchyard's own check of the finished workspace: `Err(why)` fails.
    check: fn(&Path) -> Result<(), String>,
}

// --- the scenarios ---------------------------------------------------------

const CALC: &str = "\
def average(values):
    \"\"\"The arithmetic mean of values; 0.0 for an empty list.\"\"\"
    return sum(values) / len(values)


def clamp(value, low, high):
    \"\"\"value limited to [low, high].\"\"\"
    return max(low, min(value, high))
";

const TEST_CALC: &str = "\
import unittest

from calc import average, clamp


class CalcTest(unittest.TestCase):
    def test_average(self):
        self.assertEqual(average([1, 2, 3]), 2)

    def test_average_of_nothing(self):
        self.assertEqual(average([]), 0.0)

    def test_clamp(self):
        self.assertEqual(clamp(5, 0, 3), 3)
        self.assertEqual(clamp(-1, 0, 3), 0)


if __name__ == \"__main__\":
    unittest.main()
";

fn python(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("python3")
        .args(args)
        .current_dir(dir)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .map_err(|e| format!("python3: {e}"))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if out.status.success() { Ok(text) } else { Err(text.chars().take(800).collect()) }
}

fn bugfix() -> Scenario {
    Scenario {
        name: "bugfix",
        title: "Fix average() for an empty list",
        objective: "average([]) raises ZeroDivisionError; it must return 0.0 as its docstring says. \
                    The fix belongs in calc.py; the tests in test_calc.py describe the expected behaviour \
                    (run them with `python3 -m unittest`)."
            .into(),
        acceptance: vec![
            "average([]) returns 0.0",
            "python3 -m unittest passes",
            "test_calc.py is unchanged",
        ],
        files: vec![("calc.py", CALC), ("test_calc.py", TEST_CALC)],
        check: |ws| {
            let test = std::fs::read_to_string(ws.join("test_calc.py")).map_err(|e| e.to_string())?;
            if test != TEST_CALC {
                return Err("test_calc.py was changed".into());
            }
            python(ws, &["-m", "unittest", "-q"]).map(|_| ())
        },
    }
}

const TEXT: &str = "\
def words(text):
    \"\"\"The words of text, lowercased.\"\"\"
    return [w.lower() for w in text.split()]
";

const CLI: &str = "\
import sys

from text import words


def main(argv):
    if len(argv) < 2:
        print(\"usage: cli.py words TEXT\")
        return 2
    command, rest = argv[0], \" \".join(argv[1:])
    if command == \"words\":
        print(\" \".join(words(rest)))
        return 0
    print(f\"unknown command: {command}\")
    return 2


if __name__ == \"__main__\":
    sys.exit(main(sys.argv[1:]))
";

fn feature() -> Scenario {
    Scenario {
        name: "feature",
        title: "Add a slug command",
        objective: "Add slugify(text) to text.py: lowercase, every run of characters other than a-z and 0-9 \
                    becomes one '-', no '-' at either end (\"Hello, World!\" -> \"hello-world\"). Then add a \
                    `slug` command to cli.py that prints slugify of the rest of the arguments \
                    (`python3 cli.py slug Hello, World!` prints hello-world). Keep the `words` command as it is."
            .into(),
        acceptance: vec![
            "text.slugify follows the rule above",
            "python3 cli.py slug Hello, World! prints hello-world",
            "the words command is unchanged",
        ],
        files: vec![("text.py", TEXT), ("cli.py", CLI)],
        check: |ws| {
            python(
                ws,
                &[
                    "-c",
                    "from text import slugify\n\
                     cases = {'Hello, World!': 'hello-world', '  A--b  ': 'a-b', 'x': 'x', '***': '', 'Ünï 42': 'n-42'}\n\
                     bad = {k: slugify(k) for k, v in cases.items() if slugify(k) != v}\n\
                     assert not bad, bad",
                ],
            )?;
            let out = python(ws, &["cli.py", "slug", "Hello,", "World!"])?;
            if out.trim() != "hello-world" {
                return Err(format!("cli.py slug printed {out:?}"));
            }
            let out = python(ws, &["cli.py", "words", "A b"])?;
            if out.trim() != "a b" {
                return Err(format!("cli.py words printed {out:?}"));
            }
            Ok(())
        },
    }
}

const SETTINGS: &str = "\
import os

from defaults import DEFAULTS


def setting(name):
    \"\"\"A setting: the APP_<NAME> environment variable, else its default.\"\"\"
    value = os.environ.get(\"APP_\" + name.upper())
    return value if value is not None else DEFAULTS[name]
";

const DEFAULTS: &str = "\
DEFAULTS = {
    \"timeout\": 30,
    \"attempts\": 4,
    \"region\": \"eu-north-1\",
}
";

const CLIENT: &str = "\
from settings import setting


def fetch(url, transport):
    tries = int(setting(\"attempts\")) + 1
    for _ in range(tries):
        response = transport(url, timeout=int(setting(\"timeout\")))
        if response.ok:
            return response
    raise RuntimeError(f\"{url} failed {tries} times\")
";

fn investigation() -> Scenario {
    Scenario {
        name: "investigation",
        title: "How many times does fetch() try?",
        objective: "Find out, without changing any code, how many times client.fetch() calls the transport \
                    at most by default, and which environment variable changes it. Write the answer to \
                    docs/answer.md: the number on a line `Tries: N` and the variable on a line `Variable: NAME`, \
                    then one or two sentences of explanation."
            .into(),
        acceptance: vec!["docs/answer.md names the default number of tries and the variable", "no code changed"],
        files: vec![("settings.py", SETTINGS), ("defaults.py", DEFAULTS), ("client.py", CLIENT)],
        check: |ws| {
            let answer = std::fs::read_to_string(ws.join("docs/answer.md")).map_err(|e| format!("docs/answer.md: {e}"))?;
            let line = |key: &str| {
                answer.lines().find_map(|l| l.trim().strip_prefix(key).map(|v| v.trim().trim_matches('`').to_owned()))
            };
            if line("Tries:").as_deref() != Some("5") {
                return Err(format!("Tries line: {:?}", line("Tries:")));
            }
            if line("Variable:").as_deref() != Some("APP_ATTEMPTS") {
                return Err(format!("Variable line: {:?}", line("Variable:")));
            }
            for (path, text) in [("settings.py", SETTINGS), ("defaults.py", DEFAULTS), ("client.py", CLIENT)] {
                if std::fs::read_to_string(ws.join(path)).ok().as_deref() != Some(text) {
                    return Err(format!("{path} was changed"));
                }
            }
            Ok(())
        },
    }
}

// --- the measurement (pure over the journal and the team's record) ----------

/// What one run cost and produced. Absent figures stay `null`, never 0.
#[derive(Debug, Default, serde::Serialize)]
struct Measure {
    turns: u32,
    turns_failed: u32,
    turns_interrupted: u32,
    turns_without_usage: u32,
    /// Prompt tokens sent, cache reads and writes included (summed per turn).
    input_tokens: u64,
    cached_input_tokens: u64,
    cache_write_tokens: Option<u64>,
    output_tokens: u64,
    total_tokens: u64,
    cost_usd_estimate: Option<f64>,
    requests: u64,
    max_request_tokens: Option<u64>,
    compactions: u32,
    sessions: u32,
    /// Sessions outside the team's record (goal checks, diagnoses).
    side_sessions: u32,
    side_tokens: u64,
}

fn add(a: &mut Option<u64>, b: Option<u64>) {
    if let Some(b) = b {
        *a = Some(a.unwrap_or(0) + b);
    }
}

/// Everything in this Core is the benchmark's: every session counts.
fn measure(events: &[switchyard_events::EventEnvelope], team_sessions: &BTreeSet<Uuid>) -> Measure {
    let mut m = Measure::default();
    let mut sessions = BTreeSet::new();
    let mut side = BTreeSet::new();
    for e in events {
        let p = &e.payload;
        match e.event_type.as_str() {
            "agent.turn_completed" => {
                m.turns += 1;
                if p["interrupted"].as_bool() == Some(true) {
                    m.turns_interrupted += 1;
                } else if p["success"].as_bool() == Some(false) {
                    m.turns_failed += 1;
                }
                let u = &p["usage"];
                let total = u["total_tokens"].as_u64();
                match total {
                    Some(t) => {
                        m.total_tokens += t;
                        m.input_tokens += u["input_tokens"].as_u64().unwrap_or(0);
                        m.cached_input_tokens += u["cached_input_tokens"].as_u64().unwrap_or(0);
                        m.output_tokens += u["output_tokens"].as_u64().unwrap_or(0);
                    }
                    None => m.turns_without_usage += 1,
                }
                add(&mut m.cache_write_tokens, p["requests"]["cache_write_tokens"].as_u64());
                if let Some(c) = p["turn_cost_usd"].as_f64() {
                    m.cost_usd_estimate = Some(m.cost_usd_estimate.unwrap_or(0.0) + c);
                }
                if let Some(s) = e.context.session_id {
                    sessions.insert(s);
                    if !team_sessions.contains(&s) {
                        side.insert(s);
                        m.side_tokens += total.unwrap_or(0);
                    }
                }
            }
            "diagnostic.request" => {
                m.requests += 1;
                if let Some(t) = p["input_tokens"].as_u64() {
                    m.max_request_tokens = Some(m.max_request_tokens.unwrap_or(0).max(t));
                }
            }
            "diagnostic.compaction" => m.compactions += 1,
            _ => {}
        }
    }
    m.sessions = sessions.len() as u32;
    m.side_sessions = side.len() as u32;
    m
}

/// How the team got there, from `organizations.get`.
fn team_record(o: &OrganizationInfo) -> Value {
    let members: Vec<Value> = o
        .usage
        .breakdown
        .iter()
        .flat_map(|b| &b.members)
        .map(|r| {
            json!({ "agent": r.agent, "roles": r.roles, "provider": r.provider, "model": r.model,
                    "sessions": r.sessions, "turns": r.totals.turns, "total_tokens": r.totals.total_tokens,
                    "requests": r.totals.requests })
        })
        .collect();
    json!({
        "status": o.status,
        "reason": o.reason,
        "supervision_turns": o.usage.supervision_turns,
        "agents": o.agents.len(),
        "tasks": o.tasks.iter().map(|t| json!({ "key": t.key, "work": t.work, "state": t.state })).collect::<Vec<_>>(),
        "corrections": o.tasks.iter().map(|t| t.corrections).sum::<u32>(),
        "retries": o.tasks.iter().map(|t| t.retries).sum::<u32>(),
        "auto_accepted": o.context.iter().filter(|c| c.text.contains("without a supervision turn")).count(),
        "members": members,
    })
}

// --- the harness -------------------------------------------------------------

fn commit_all(repo: &Path) {
    run_git(repo, &["add", "--", "."]);
    run_git(repo, &["-c", "user.email=b@b", "-c", "user.name=bench", "commit", "-qm", "fixture"]);
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn git_head() -> (Option<String>, bool) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(&root)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    let head = out(&["rev-parse", "--short", "HEAD"]);
    let dirty = out(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    (head, dirty)
}

fn results_file() -> PathBuf {
    env("SWITCHYARD_BENCH_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/bench/results.jsonl"))
}

async fn all_events(c: &CoreClient) -> Vec<switchyard_events::EventEnvelope> {
    let mut out = Vec::new();
    let mut after = None;
    loop {
        let page = c
            .call::<EventsList>(EventsListParams {
                after_seq: after,
                event_types: vec![
                    "agent.turn_completed".into(),
                    "diagnostic.request".into(),
                    "diagnostic.compaction".into(),
                ],
                limit: Some(switchyard_protocol::methods::MAX_EVENTS_PAGE),
                ..Default::default()
            })
            .await
            .unwrap()
            .events;
        let Some(last) = page.last().map(|e| e.seq) else { break };
        after = Some(last);
        out.extend(page);
    }
    out
}

struct Run {
    lead: RoleBinding,
    timeout: Duration,
    /// Real CLIs: record the result line.
    record: bool,
    /// The project's review gate (on for real runs, as the app's default).
    require_review: bool,
    /// Which real CLIs the run could use (recorded with the result).
    providers: Value,
    /// Where a real run's Core data directory (journal, workspaces) is kept
    /// after the run, failed or not; recorded with the result.
    artifacts: Option<PathBuf>,
}

/// Runs one scenario to the end of the team's work and returns its result line.
async fn run(core: &TestCore, s: &Scenario, how: &Run) -> Value {
    let (c, _rx) = core.connect().await;
    let repo = git_repo(core.dir.path(), s.name);
    for (path, text) in &s.files {
        std::fs::write(repo.join(path), text).unwrap();
    }
    commit_all(&repo);
    let project =
        c.call::<ProjectsAdd>(ProjectsAddParams { path: repo.display().to_string() }).await.unwrap().project;
    // Auto mode: file changes and commands in the workspace run; releases still ask.
    c.call::<PoliciesSetAutoMode>(PoliciesSetAutoModeParams {
        project_id: project.id,
        enabled: true,
        expected_revision: 0,
    })
    .await
    .unwrap();
    if !how.require_review {
        c.call::<IntegrationsSetSettings>(IntegrationsSetSettingsParams {
            project_id: project.id,
            require_review: false,
        })
        .await
        .unwrap();
    }
    let task = c
        .call::<TasksCreate>(TasksCreateParams {
            project_id: project.id,
            title: s.title.into(),
            description: Some(s.objective.clone()),
            kind: Some(TaskKind::Implementation),
            priority: None,
            acceptance_criteria: s.acceptance.iter().map(|a| (*a).to_owned()).collect(),
            depends_on: vec![],
            parent_task_id: None,
            publish: true,
        })
        .await
        .unwrap()
        .task
        .id;
    let started = Instant::now();
    c.call::<WorkflowsStart>(WorkflowsStartParams {
        task_id: task,
        overrides: Default::default(),
        workspace_id: None,
        definition: Some("organization".into()),
        lead: Some(how.lead.clone()),
    })
    .await
    .unwrap();

    let (mut denied, mut answered) = (0u32, 0u32);
    let (end, o) = loop {
        let o =
            c.call::<OrganizationsGet>(TaskIdParams { task_id: task }).await.unwrap().organization.unwrap();
        let d = c.call::<TasksGet>(TaskIdParams { task_id: task }).await.unwrap();
        let delivery = d.workflow.as_ref().is_some_and(|w| w.stage.as_deref() == Some("delivery"));
        if o.status == "done" || delivery {
            break ("finished", o);
        }
        if o.status == "cancelled" {
            break ("cancelled", o);
        }
        if o.question.is_some() && answered == 0 {
            answered += 1;
            println!("[{}] question: {:?}", s.name, o.question);
            c.call::<OrganizationsAnswer>(OrganizationsAnswerParams {
                task_id: task,
                text: "Decide yourself with the information you have; choose the simplest option that meets the \
                       acceptance criteria."
                    .into(),
            })
            .await
            .unwrap();
        } else if o.question.is_some() || (o.status == "waiting" && o.activity.kind == "idle") {
            break ("waiting", o);
        }
        let pending = c
            .call::<ApprovalsList>(ApprovalsListParams {
                status: Some(ApprovalStatus::Pending),
                project_id: Some(project.id),
                ..Default::default()
            })
            .await
            .unwrap()
            .approvals;
        for a in pending {
            denied += 1;
            println!("[{}] denied: {} {}", s.name, a.tool_name, a.input);
            let _ = c
                .call::<ApprovalsDecide>(ApprovalsDecideParams {
                    approval_id: a.id,
                    decision: ApprovalDecision::Deny,
                    note: Some("The benchmark denies what auto mode still asks.".into()),
                })
                .await;
        }
        if started.elapsed() > how.timeout {
            break ("timeout", o);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let wall_ms = started.elapsed().as_millis() as u64;

    let ws =
        c.call::<WorkspacesGet>(WorkspaceIdParams { workspace_id: o.workspace_id }).await.unwrap().workspace;
    let passed = if end == "finished" { (s.check)(Path::new(&ws.path)) } else { Err(format!("ended {end}")) };
    let team_sessions: BTreeSet<Uuid> =
        o.usage.breakdown.iter().flat_map(|b| &b.sessions).map(|s| s.session_id).collect();
    let m = measure(&all_events(&c).await, &team_sessions);
    // A run that did not finish: what the team was doing, for diagnosing a stall.
    let stall = if end == "finished" {
        Value::Null
    } else {
        let recent = c
            .call::<EventsList>(EventsListParams { limit: Some(MAX_EVENTS_PAGE), ..Default::default() })
            .await
            .map(|r| r.events)
            .unwrap_or_default();
        let tail: Vec<String> = recent
            .iter()
            .rev()
            .take(40)
            .rev()
            .map(|e| {
                let p = e.payload.to_string();
                format!("{} {} {}", e.occurred_at_ms, e.event_type, p.chars().take(300).collect::<String>())
            })
            .collect();
        json!({ "activity": o.activity, "queued_checkpoints": o.queued_checkpoints, "question": o.question,
                "goal_keeper": o.goal_keeper, "interventions": o.interventions.len(),
                "team_status": o.team_status, "interrupting": o.interrupting, "events": tail })
    };
    let (head, dirty) = git_head();
    let line = json!({
        "stall": stall,
        "scenario": s.name,
        "label": env("SWITCHYARD_BENCH_LABEL"),
        "git": head,
        "dirty": dirty,
        "at_ms": switchyard_events::now_ms(),
        "lead": { "provider": how.lead.provider, "model": how.lead.model },
        "providers": how.providers,
        "artifacts": how.artifacts,
        "end": end,
        "passed": passed.is_ok(),
        "failure": passed.as_ref().err(),
        "wall_ms": wall_ms,
        "approvals_denied": denied,
        "questions_answered": answered,
        "measure": m,
        "team": team_record(&o),
    });
    println!("[{}] {}", s.name, serde_json::to_string_pretty(&line).unwrap());
    if how.record {
        let path = results_file();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).unwrap();
        writeln!(f, "{line}").unwrap();
        println!("[{}] recorded in {}", s.name, path.display());
    }
    line
}

/// The providers a real run uses: Claude always; Codex only with
/// `SWITCHYARD_REAL_CODEX=1` (and, for a version other than the tested one,
/// `SWITCHYARD_ALLOW_UNTESTED_CODEX=1`). Every other CLI points at a path that
/// does not exist, never at a fake, so no fake can take part in a measured run.
fn real_providers() -> (RealCli, bool) {
    let codex = common::real_cli_opt_in(std::env::var(common::ENV_REAL_CODEX).ok().as_deref());
    let untested = std::env::var("SWITCHYARD_ALLOW_UNTESTED_CODEX").as_deref() == Ok("1");
    (RealCli { claude: true, codex, gemini: false }, untested)
}

async fn real(s: Scenario) {
    log_core();
    let (cli, untested) = real_providers();
    let Some(core) = TestCore::start_real(cli, |c| {
        c.agent_ready_timeout = Duration::from_secs(90);
        c.allow_untested_codex = untested;
        if !cli.codex {
            c.codex_executable = Some(PathBuf::from("/nonexistent/codex"));
        }
        c.gemini_executable = Some(PathBuf::from("/nonexistent/gemini"));
    })
    .await
    else {
        return;
    };
    let how = Run {
        lead: RoleBinding { provider: "claude_code".into(), model: env("SWITCHYARD_BENCH_LEAD_MODEL") },
        timeout: Duration::from_secs(
            60 * env("SWITCHYARD_BENCH_TIMEOUT_MIN").and_then(|m| m.parse().ok()).unwrap_or(40),
        ),
        record: true,
        require_review: true,
        providers: json!({ "claude_code": true, "codex": cli.codex, "codex_untested_allowed": untested, "gemini": false }),
        artifacts: Some(runs_dir().join(format!(
            "{}-{}-{}",
            env("SWITCHYARD_BENCH_LABEL").unwrap_or_else(|| "unlabelled".into()),
            s.name,
            switchyard_events::now_ms()
        ))),
    };
    let line = run(&core, &s, &how).await;
    // Keep the run's Core data (the journal, the workspaces) for diagnosis,
    // whatever the result: Core stops first, so the database is complete.
    let mut core = core;
    core.stop().await;
    if let Some(to) = &how.artifacts {
        std::fs::create_dir_all(to).unwrap();
        let copied = std::process::Command::new("cp")
            .arg("-R")
            .arg(core.dir.path().join("data"))
            .arg(to)
            .status()
            .is_ok_and(|s| s.success());
        println!(
            "[{}] Core data kept in {} ({})",
            s.name,
            to.display(),
            if copied { "copied" } else { "COPY FAILED" }
        );
    }
    assert_eq!(line["passed"], true, "{}: {}", s.name, line["failure"]);
}

/// Core's log for real runs, in `target/bench/runs/` (one file per test process).
fn log_core() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let dir = runs_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("core-{}.log", switchyard_events::now_ms()));
        let file = std::fs::File::create(&path).unwrap();
        let _ = tracing_subscriber::fmt()
            .with_writer(std::sync::Mutex::new(file))
            .with_ansi(false)
            .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
            .try_init();
        println!("Core log: {}", path.display());
    });
}

fn runs_dir() -> PathBuf {
    results_file().parent().unwrap().join("runs")
}

#[tokio::test]
#[ignore = "real CLIs (model quota): SWITCHYARD_REAL_CLAUDE=1"]
async fn bench_bugfix() {
    real(bugfix()).await;
}

#[tokio::test]
#[ignore = "real CLIs (model quota): SWITCHYARD_REAL_CLAUDE=1"]
async fn bench_feature() {
    real(feature()).await;
}

#[tokio::test]
#[ignore = "real CLIs (model quota): SWITCHYARD_REAL_CLAUDE=1"]
async fn bench_investigation() {
    real(investigation()).await;
}

// --- the harness itself, with the fakes ----------------------------------------

fn hex(v: &Value) -> String {
    v.to_string().bytes().map(|b| format!("{b:02x}")).collect()
}

fn script(spec: &Value) -> String {
    format!("[fake:report:{}]", hex(spec))
}

fn directive(d: Value) -> Value {
    json!({ "text": format!("Checked.\n\n```switchyard-org\n{d}\n```") })
}

/// The fixtures' own checks: the untouched fixtures fail, a correct solution passes.
#[test]
fn the_checks_tell_a_solution_from_the_fixture() {
    if python(Path::new("."), &["-c", "pass"]).is_err() {
        eprintln!("skipped: no python3");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    for s in [bugfix(), feature(), investigation()] {
        for (p, t) in &s.files {
            std::fs::write(ws.join(p), t).unwrap();
        }
        assert!((s.check)(ws).is_err(), "{}: the fixture itself must fail", s.name);
    }
    std::fs::write(
        ws.join("calc.py"),
        CALC.replace(
            "return sum(values) / len(values)",
            "return sum(values) / len(values) if values else 0.0",
        ),
    )
    .unwrap();
    (bugfix().check)(ws).unwrap();
    std::fs::write(
        ws.join("text.py"),
        format!("{TEXT}\n\nimport re\n\n\ndef slugify(text):\n    return re.sub(r'[^a-z0-9]+', '-', text.lower()).strip('-')\n"),
    )
    .unwrap();
    std::fs::write(
        ws.join("cli.py"),
        CLI.replace("from text import words", "from text import slugify, words").replace(
            "    print(f\"unknown command",
            "    if command == \"slug\":\n        print(slugify(rest))\n        return 0\n    print(f\"unknown command",
        ),
    )
    .unwrap();
    (feature().check)(ws).unwrap();
    std::fs::create_dir_all(ws.join("docs")).unwrap();
    std::fs::write(ws.join("docs/answer.md"), "Tries: 5\nVariable: `APP_ATTEMPTS`\n\nattempts + 1.\n")
        .unwrap();
    (investigation().check)(ws).unwrap();
    std::fs::write(ws.join("docs/answer.md"), "Tries: 4\nVariable: APP_ATTEMPTS\n").unwrap();
    assert!((investigation().check)(ws).is_err(), "the off-by-one answer fails");
}

/// The harness with the fake CLIs: a scripted lead and member finish the
/// scenario, the check runs on the workspace, and every turn and request in
/// the journal is in the measure.
#[tokio::test]
async fn the_harness_measures_a_scripted_team() {
    let core = TestCore::start_with(|_| {}).await;
    let worker = json!({ "implement": [
        { "tool": "write:docs/answer.md", "report": { "type": "implementation", "summary": "Wrote the answer",
            "changed_files": ["docs/answer.md"], "acceptance": [{ "criterion": "answer", "met": true }] } } ]});
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One specialist.", "agents": [
            { "key": "impl", "title": "Implementer", "kind": "specialist", "responsibility": "r", "scope": ["docs"], "provider": "claude_code" }],
            "tasks": [{ "key": "answer", "title": "Answer", "work": "implementation", "owner": "impl",
                "description": format!("Write it. {}", script(&worker)) }] })),
        directive(json!({ "summary": "ok", "assessments": [{ "task": "answer", "verdict": "accept" }] })),
        directive(json!({ "summary": "Finished. Outstanding: none.", "done": true })),
    ]});
    let s = Scenario {
        name: "scripted",
        title: "Scripted",
        objective: format!("Answer. {}", script(&lead)),
        acceptance: vec!["docs/answer.md exists"],
        files: vec![("README.md", "fixture\n")],
        check: |ws| if ws.join("docs/answer.md").exists() { Ok(()) } else { Err("no answer".into()) },
    };
    let how = Run {
        lead: RoleBinding { provider: "claude_code".into(), model: None },
        timeout: Duration::from_secs(90),
        record: false,
        require_review: false,
        providers: json!("fakes"),
        artifacts: None,
    };
    let line = run(&core, &s, &how).await;
    assert_eq!((line["end"].as_str(), line["passed"].as_bool()), (Some("finished"), Some(true)), "{line:#}");
    let m = &line["measure"];
    assert!(m["turns"].as_u64().unwrap() >= 4, "three lead turns and a member turn: {m}");
    assert_eq!(m["turns_failed"], 0, "{m}");
    assert_eq!(line["team"]["supervision_turns"], 3, "{line:#}");
    let keys: Vec<&str> =
        line["team"]["tasks"].as_array().unwrap().iter().map(|t| t["key"].as_str().unwrap()).collect();
    assert!(keys.contains(&"answer"), "{keys:?}");
    // The team's own attribution and the journal agree on the team's tokens.
    let team: u64 =
        line["team"]["members"].as_array().unwrap().iter().map(|r| r["total_tokens"].as_u64().unwrap()).sum();
    assert_eq!(team + m["side_tokens"].as_u64().unwrap(), m["total_tokens"].as_u64().unwrap(), "{line:#}");
}
