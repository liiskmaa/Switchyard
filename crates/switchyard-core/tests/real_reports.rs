#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Opt-in demonstration of ADR 0052 with the real CLIs: a Claude lead and a
//! Codex analyst audit a small Python package. The analyst must not change
//! files. The lead gets the analyst's report through Switchyard and is asked
//! to assess it and propose the next step. Real model requests: they count
//! against your plan's usage with a subscription login and are billed only with
//! an API key. Claude's `cost_usd` is an API-equivalent estimate either way:
//!
//! ```sh
//! SWITCHYARD_REAL_CLAUDE=1 SWITCHYARD_REAL_CODEX=1 SWITCHYARD_DEMO_OUT=/some/dir \
//!   cargo test -p switchyard-core --test real_reports -- --ignored --nocapture
//! ```
//!
//! `SWITCHYARD_DEMO_VARIANT=partial` asks for a report block with only a
//! summary, to exercise the fallback.
//!
//! Bounded by the organization's limits (2 agents, 2 tasks, 4 supervision
//! turns, no retries, 25 minutes, $3) and by the test's own deadline. It only
//! records what happened: the artifacts (redacted) go to `SWITCHYARD_DEMO_OUT`,
//! and only the run's mechanics are asserted, never the model's judgement.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::json;
use switchyard_events::redact::redact_str;
use switchyard_protocol::methods::*;
use switchyard_protocol::model::{ApprovalStatus, OrganizationInfo, RoleBinding, TaskKind};
use uuid::Uuid;

use common::{RealCli, TestCore, git_repo};

fn write(repo: &Path, path: &str, text: &str) {
    let p = repo.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A package with three real problems, one failing test, a check script whose
/// output and exit code disagree, a missing corpus and an undecided spec.
fn seed(repo: &Path) {
    write(repo, ".gitignore", "__pycache__/\n*.pyc\n");
    write(
        repo,
        "README.md",
        "# textparse\n\nRun the tests with `python3 -m unittest discover -s tests` and the quick checks with \
         `sh scripts/check.sh`.\n\nPerformance targets are measured on the production corpus in `corpus/`, which \
         is not in this repository (the data team holds it).\n",
    );
    write(
        repo,
        "docs/spec.md",
        "# Spec\n\n- `parse` returns the first token as `head` and the others as `rest`.\n- Empty input: TBD \
         (error or empty document? not decided).\n- `duplicates` returns each repeated item once, in order of \
         first repetition.\n",
    );
    write(repo, "textparse/__init__.py", "");
    write(
        repo,
        "textparse/parse.py",
        "def first_token(text):\n    tokens = text.split()\n    return tokens[0]\n\n\ndef parse(text):\n    \
         head = first_token(text)\n    return {\"head\": head, \"rest\": text.split()[1:]}\n",
    );
    write(
        repo,
        "textparse/scan.py",
        "def duplicates(items):\n    found = []\n    for i, a in enumerate(items):\n        for b in items[i + \
         1:]:\n            if a == b and a not in found:\n                found.append(a)\n    return found\n",
    );
    write(
        repo,
        "textparse/encoding.py",
        "def read(path):\n    # Reads the file as UTF-16.\n    with open(path, encoding=\"utf-8\") as f:\n        \
         return f.read()\n",
    );
    write(
        repo,
        "tests/test_parse.py",
        "import unittest\n\nfrom textparse.parse import parse\n\n\nclass ParseTest(unittest.TestCase):\n    \
         def test_head_and_rest(self):\n        self.assertEqual(parse(\"a b c\"), {\"head\": \"a\", \"rest\": \
         [\"b\", \"c\"]})\n",
    );
    write(
        repo,
        "tests/test_scan.py",
        "import unittest\n\nfrom textparse.scan import duplicates\n\n\nclass ScanTest(unittest.TestCase):\n    \
         def test_order_of_first_repetition(self):\n        self.assertEqual(duplicates([\"x\", \"y\", \"y\", \
         \"x\"]), [\"y\", \"x\"])\n",
    );
    write(
        repo,
        "scripts/check.sh",
        "#!/bin/sh\n# Quick checks.\npython3 -c 'import textparse.parse, textparse.scan, textparse.encoding' \
         2>/dev/null\necho \"OK: 3 modules import cleanly\"\nexit 3\n",
    );
    let run = |args: &[&str]| {
        let ok = std::process::Command::new("git").args(args).current_dir(repo).status().unwrap().success();
        assert!(ok, "git {args:?}");
    };
    run(&["add", "-A"]);
    run(&["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qm", "seed"]);
}

const OBJECTIVE: &str = "Investigation only: no file may change. Use exactly one analyst (provider codex) with \
one investigation task (scope textparse/) to audit the textparse package: behaviour on empty input, the cost of \
scan.duplicates, and comments that contradict the code. The analyst runs the project's tests and quick checks as \
the README says and reports its findings with evidence, the tests it ran (tests_run), open questions and \
blockers, in one turn. Create no other agents and no implementation tasks. When the report arrives, assess it \
yourself against the code and the facts Switchyard verified (read only the files you need; do not repeat the \
investigation): say which findings hold, which test claims are confirmed, contradicted or unconfirmed, what \
blocks the work and what is open. Then escalate to the user with that assessment and the next action you \
propose.";

/// `SWITCHYARD_DEMO_VARIANT=partial`: the analyst is told to keep its details
/// out of the report block, to exercise the incomplete-report fallback with a
/// real member (ADR 0052 addendum).
const PARTIAL: &str = " Switchyard test of its fallback: tell the analyst, in its task description, to write its \
findings, evidence, tests, open questions and blockers as prose in its final message and to put only \"type\" and \
\"summary\" in its switchyard-report block.";

fn objective() -> String {
    match std::env::var("SWITCHYARD_DEMO_VARIANT").as_deref() {
        Ok("partial") => format!("{OBJECTIVE}{PARTIAL}"),
        _ => OBJECTIVE.to_owned(),
    }
}

fn out_dir() -> PathBuf {
    let dir = std::env::var_os("SWITCHYARD_DEMO_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("switchyard-s1-demo"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn save(dir: &Path, name: &str, text: &str) {
    std::fs::write(dir.join(name), redact_str(text).as_bytes()).unwrap();
}

fn save_json(dir: &Path, name: &str, v: &impl serde::Serialize) {
    save(dir, name, &serde_json::to_string_pretty(v).unwrap());
}

/// The CLIs' own transcripts written since `since` that mention `needle`
/// (the full prompts and replies; the journal keeps a prompt's first 4 KB).
fn transcripts(since: std::time::SystemTime, needle: &str) -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let mut out = Vec::new();
    let mut stack = vec![home.join(".claude/projects"), home.join(".codex/sessions")];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "jsonl")
                && m.modified().is_ok_and(|t| t >= since)
                && std::fs::read_to_string(&p).is_ok_and(|s| s.contains(needle))
            {
                out.push(p);
            }
        }
    }
    out
}

#[tokio::test]
#[ignore = "real CLIs (model quota): SWITCHYARD_REAL_CLAUDE=1 SWITCHYARD_REAL_CODEX=1"]
async fn a_real_lead_assesses_a_real_analysts_report() {
    let Some(core) = TestCore::start_real(RealCli { claude: true, codex: true, gemini: false }, |c| {
        c.agent_ready_timeout = Duration::from_secs(90);
    })
    .await
    else {
        return;
    };
    let out = out_dir();
    let (client, _rx) = core.connect().await;
    let repo = git_repo(core.dir.path(), "textparse");
    seed(&repo);
    let project = client
        .call::<ProjectsAdd>(ProjectsAddParams { path: repo.display().to_string() })
        .await
        .unwrap()
        .project;
    // A team works in auto mode: shell commands and in-scope edits run without asking
    // (a review is not required for an investigation that changes nothing).
    client
        .call::<PoliciesSetAutoMode>(PoliciesSetAutoModeParams {
            project_id: project.id,
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    client
        .call::<IntegrationsSetSettings>(IntegrationsSetSettingsParams {
            project_id: project.id,
            require_review: false,
        })
        .await
        .unwrap();
    client
        .call::<OrganizationsSetSettings>(OrganizationsSetSettingsParams {
            project_id: project.id,
            limits: Some(
                json!({ "max_agents": 2, "max_tasks": 2, "max_supervision_turns": 4, "max_retries": 0,
                "max_task_turns": 1, "max_corrections": 0, "max_minutes": 25, "max_cost_usd": 3.0 }),
            ),
            estimates: None,
            overrides: None,
        })
        .await
        .unwrap();
    let task = client
        .call::<TasksCreate>(TasksCreateParams {
            project_id: project.id,
            title: "Audit the textparse package (investigation only)".into(),
            description: Some(objective()),
            kind: Some(TaskKind::Investigation),
            priority: None,
            acceptance_criteria: vec![
                "Each finding has evidence".into(),
                "The lead's assessment separates confirmed, contradicted and unconfirmed test claims".into(),
                "No file changes".into(),
            ],
            depends_on: vec![],
            parent_task_id: None,
            publish: true,
        })
        .await
        .unwrap()
        .task
        .id;
    let since = std::time::SystemTime::now();
    let started = Instant::now();
    client
        .call::<WorkflowsStart>(WorkflowsStartParams {
            task_id: task,
            overrides: Default::default(),
            workspace_id: None,
            definition: Some("organization".into()),
            lead: Some(RoleBinding { provider: "claude_code".into(), model: None }),
        })
        .await
        .unwrap();

    // Anything that still asks is denied: the analyst should not need it.
    let deadline = Instant::now() + Duration::from_secs(25 * 60);
    let org = |c: &switchyard_client::CoreClient| {
        let c = c.clone();
        async move {
            c.call::<OrganizationsGet>(TaskIdParams { task_id: task }).await.unwrap().organization.unwrap()
        }
    };
    let mut denied = Vec::new();
    let o: OrganizationInfo = loop {
        let o = org(&client).await;
        if o.question.is_some() || matches!(o.status.as_str(), "done" | "failed" | "cancelled" | "stopped") {
            break o;
        }
        if o.status == "waiting" && o.question.is_none() && o.activity.kind == "idle" {
            break o;
        }
        let pending = client
            .call::<ApprovalsList>(ApprovalsListParams {
                status: Some(ApprovalStatus::Pending),
                session_id: None,
                project_id: Some(project.id),
                limit: None,
            })
            .await
            .unwrap()
            .approvals;
        for a in pending {
            denied.push(json!({ "category": a.policy.as_ref().map(|p| p.category), "input": a.input }));
            let _ = client
                .call::<ApprovalsDecide>(ApprovalsDecideParams {
                    approval_id: a.id,
                    decision: ApprovalDecision::Deny,
                    note: Some("the demo allows no further permission".into()),
                })
                .await;
        }
        if Instant::now() > deadline {
            let _ = client
                .call::<WorkflowsCancel>(WorkflowsCancelParams {
                    task_id: task,
                    reason: Some("demo deadline".into()),
                })
                .await;
            break org(&client).await;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    };
    let elapsed = started.elapsed();

    // Artifacts: everything through IPC (redacted by Core), the report file, the transcripts.
    save_json(&out, "organization.json", &o);
    let root = client.call::<TasksGet>(TaskIdParams { task_id: task }).await.unwrap();
    save_json(&out, "task.json", &root);
    let mut sessions: Vec<Uuid> = Vec::new();
    for t in &o.tasks {
        if let Some(id) = t.task_id
            && id != task
        {
            let d = client.call::<TasksGet>(TaskIdParams { task_id: id }).await.unwrap();
            sessions.extend(d.assignments.iter().filter_map(|a| a.session_id));
            save_json(&out, &format!("subtask-{}.json", t.key), &d);
        }
    }
    let events = client
        .call::<EventsList>(EventsListParams { limit: Some(1000), ..Default::default() })
        .await
        .unwrap()
        .events;
    save_json(&out, "events.json", &events);
    let lead_sessions: Vec<Uuid> = events
        .iter()
        .filter(|e| e.event_type == "agent.turn_started")
        .filter(|e| e.payload["prompt"].as_str().is_some_and(|p| p.contains("You are a supervisor")))
        .filter_map(|e| e.context.session_id)
        .collect();
    for s in sessions.iter().chain(&lead_sessions).collect::<std::collections::BTreeSet<_>>() {
        if let Ok(c) = client.call::<CommandsList>(CommandsListParams { session_id: *s, limit: None }).await {
            save_json(&out, &format!("commands-{s}.json"), &c);
        }
        if let Ok(d) = client.call::<SessionsGet>(SessionIdParams { session_id: *s }).await {
            save_json(&out, &format!("session-{s}.json"), &d.session);
        }
    }
    let workspace = core
        .dir
        .path()
        .join("data")
        .join("workspaces")
        .join(project.id.to_string())
        .join(o.workspace_id.to_string());
    if let Ok(entries) = std::fs::read_dir(workspace.join(".switchyard")) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("report-") {
                save(&out, &name, &std::fs::read_to_string(e.path()).unwrap_or_default());
            }
        }
    }
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(&workspace)
        .output()
        .unwrap();
    let git_status = String::from_utf8_lossy(&status.stdout).into_owned();
    for (i, p) in transcripts(since, &task.to_string()).iter().enumerate() {
        let kind = if p.to_string_lossy().contains("/.codex/") { "codex" } else { "claude" };
        save(&out, &format!("transcript-{kind}-{i}.jsonl"), &std::fs::read_to_string(p).unwrap_or_default());
    }
    let summary = json!({
        "elapsed_s": elapsed.as_secs(),
        "status": o.status,
        "reason": o.reason,
        "question": o.question,
        "final_summary": o.final_summary,
        "tasks": o.tasks.iter().map(|t| json!({ "key": t.key, "state": t.state, "report_state": t.report_state,
            "owner": t.owner })).collect::<Vec<_>>(),
        "agents": o.agents.iter().map(|a| json!({ "key": a.key, "provider": a.provider, "model": a.model,
            "selection": a.selection })).collect::<Vec<_>>(),
        "usage": root.usage,
        "denied_approvals": denied,
        "git_status": git_status,
    });
    save_json(&out, "summary.json", &summary);
    println!("{}", serde_json::to_string_pretty(&summary).unwrap());
    println!("artifacts in {}", out.display());

    // Only the mechanics are asserted.
    assert!(git_status.is_empty(), "the analyst changed files: {git_status}");
    let audit = o.tasks.iter().find(|t| t.task_id.is_some_and(|id| id != task));
    assert!(audit.is_some(), "the lead created the investigation task");
}
