#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The command ledger and the redaction boundary (ADR 0051), end to end through
//! the three fake CLIs: what an agent's commands did (command line, cwd, exit code,
//! durations, stdout, stderr) as `commands.list` reports it, and that a secret in a
//! command or its output never reaches the journal, the database files or a client.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use switchyard_client::CoreClient;
use switchyard_protocol::methods::{
    ApprovalsList, ApprovalsListParams, CommandRecord, CommandsList, CommandsListParams, CommandsListResult,
    EventsList, EventsListParams, PoliciesSetAutoMode, PoliciesSetAutoModeParams, ProjectsAdd,
    ProjectsAddParams, SessionsSend, SessionsSendParams, SessionsStart, SessionsStartParams,
    WorkspacesCreate, WorkspacesCreateParams,
};
use uuid::Uuid;

use common::{TestCore, allow_test_command, git_repo};

/// A GitHub token shape, so the pattern rules (not a registered value) catch it.
const SECRET: &str = "ghp_Q7r8S9t0U1v2W3x4Y5z6A7b8C9d0E1f2G3h4";
const MARK: &str = "[redacted]";

struct Fixture {
    core: TestCore,
    client: CoreClient,
    project_id: Uuid,
    workspace_id: Uuid,
    ws: PathBuf,
}

async fn fixture() -> Fixture {
    let core = TestCore::start().await;
    let (client, _rx) = core.connect().await;
    let repo = git_repo(core.dir.path(), "ledger-repo");
    let project = client
        .call::<ProjectsAdd>(ProjectsAddParams { path: repo.display().to_string() })
        .await
        .unwrap()
        .project;
    let workspace = client
        .call::<WorkspacesCreate>(WorkspacesCreateParams {
            project_id: project.id,
            name: None,
            base_ref: None,
        })
        .await
        .unwrap()
        .workspace;
    Fixture {
        core,
        client,
        project_id: project.id,
        workspace_id: workspace.id,
        ws: PathBuf::from(&workspace.path),
    }
}

async fn start(f: &Fixture, provider: &str) -> Uuid {
    f.client
        .call::<SessionsStart>(SessionsStartParams {
            workspace_id: f.workspace_id,
            project_id: None,
            provider: Some(provider.into()),
            prompt: None,
            model: None,
        })
        .await
        .unwrap()
        .session
        .id
}

async fn send(f: &Fixture, id: Uuid, text: &str) {
    f.client
        .call::<SessionsSend>(SessionsSendParams { session_id: id, text: text.into(), queue_if_busy: true })
        .await
        .unwrap();
}

async fn ledger(f: &Fixture, id: Uuid) -> CommandsListResult {
    f.client.call::<CommandsList>(CommandsListParams { session_id: id, limit: None }).await.unwrap()
}

/// Waits until the session's ledger holds `n` finished calls.
async fn finished(f: &Fixture, id: Uuid, n: usize) -> CommandsListResult {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let l = ledger(f, id).await;
        if l.commands.iter().filter(|c| c.status != "running").count() >= n {
            return l;
        }
        assert!(tokio::time::Instant::now() < deadline, "ledger never had {n} finished calls: {l:#?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The scenario marker running `command` through each fake's shell tool.
fn marker(provider: &str, command: &str) -> String {
    match provider {
        "claude_code" => format!("[fake:tool:Bash|{}]", serde_json::json!({ "command": command })),
        _ => format!("[fake:cmd:{command}]"),
    }
}

/// Every byte Core persisted (database, WAL, logs) under the data directory.
fn persisted_bytes(dir: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    let mut stack = vec![dir.join("data")];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                // Agent workspaces and CLI homes hold the CLIs' own files, not Core's.
                if !matches!(p.file_name().and_then(|n| n.to_str()), Some("workspaces" | "agents" | "gemini"))
                {
                    stack.push(p);
                }
            } else if let Ok(bytes) = std::fs::read(&p) {
                out.extend(bytes);
            }
        }
    }
    out
}

fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

async fn all_events_text(f: &Fixture) -> String {
    let evs = f
        .client
        .call::<EventsList>(EventsListParams { after_seq: Some(0), limit: Some(1000), ..Default::default() })
        .await
        .unwrap()
        .events;
    serde_json::to_string(&evs).unwrap()
}

fn by_command<'a>(l: &'a CommandsListResult, needle: &str) -> &'a CommandRecord {
    l.commands
        .iter()
        .find(|c| c.command.as_deref().is_some_and(|x| x.contains(needle)))
        .unwrap_or_else(|| panic!("no call running {needle}: {l:#?}"))
}

async fn ledger_case(provider: &str) {
    let f = fixture().await;
    let ok = format!("echo {SECRET}");
    let err = format!("echoerr {SECRET}");
    let fail = "fail 3".to_owned();
    // Auto mode runs shell commands without asking. An allow rule would not do:
    // a rule keeps its exact command, secret included, as the operator wrote it.
    f.client
        .call::<PoliciesSetAutoMode>(PoliciesSetAutoModeParams {
            project_id: f.project_id,
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    let s = start(&f, provider).await;
    for c in [&ok, &err, &fail] {
        send(&f, s, &marker(provider, c)).await;
    }
    let l = finished(&f, s, 3).await;
    assert_eq!(l.total, 3, "{l:#?}");

    // The command line is recorded, redacted.
    let a = l
        .commands
        .iter()
        .find(|c| c.command.as_deref() == Some("echo [redacted]"))
        .unwrap_or_else(|| panic!("{l:#?}"));
    assert_eq!(a.command.as_deref(), Some("echo [redacted]"), "{a:#?}");
    assert_eq!(a.status, "succeeded");
    assert!(a.output.as_deref().unwrap_or_default().contains(MARK), "{a:#?}");
    assert!(a.ended_at_ms.is_some() && a.duration_ms.is_some());

    let b = by_command(&l, "echoerr");
    let failing = l.commands.iter().find(|c| c.command.as_deref() == Some(fail.as_str())).unwrap();
    assert_eq!(failing.status, "failed", "{failing:#?}");

    match provider {
        "claude_code" => {
            // Bash's streams are separate; no exit code, timing or per-command cwd.
            assert_eq!(b.stderr.as_deref(), Some(MARK), "{b:#?}");
            assert_eq!((a.exit_code, a.run_ms, a.cwd.as_deref()), (None, None, None));
            assert!(failing.output.as_deref().unwrap_or_default().contains("Exit code 3"), "{failing:#?}");
            // A non-zero exit is reported in the result's text; a zero exit is not.
            assert_eq!(failing.exit_code, Some(3), "{failing:#?}");
            assert_eq!(l.not_exposed, ["exit_code_on_success", "run_ms", "cwd"]);
        }
        "codex" => {
            assert_eq!((a.exit_code, a.run_ms), (Some(0), Some(7)));
            assert_eq!(failing.exit_code, Some(3));
            assert_eq!(a.cwd.as_deref(), Some(f.ws.to_str().unwrap()));
            // Merged streams: stderr text arrives in the output.
            assert!(b.output.as_deref().unwrap_or_default().contains(MARK), "{b:#?}");
            assert_eq!(l.not_exposed, ["stderr"]);
        }
        "gemini" => {
            assert_eq!(a.cwd.as_deref(), Some(f.ws.to_str().unwrap()));
            assert_eq!(a.exit_code, None);
            assert_eq!(l.not_exposed, ["exit_code", "run_ms", "stderr"]);
        }
        _ => unreachable!(),
    }

    // Nothing Core stored or serves holds the secret.
    let served = serde_json::to_string(&l).unwrap() + &all_events_text(&f).await;
    assert!(!served.contains(SECRET), "a client was served the secret");
    assert!(served.contains(MARK));
    assert!(!contains(&persisted_bytes(f.core.dir.path()), SECRET), "the secret reached Core's files");
}

#[tokio::test]
async fn claude_commands_are_recorded_and_redacted() {
    ledger_case("claude_code").await;
}

#[tokio::test]
async fn codex_commands_are_recorded_and_redacted() {
    ledger_case("codex").await;
}

#[tokio::test]
async fn gemini_commands_are_recorded_and_redacted() {
    ledger_case("gemini").await;
}

#[tokio::test]
async fn an_approval_for_a_command_with_a_secret_is_served_redacted() {
    let f = fixture().await;
    let s = start(&f, "claude_code").await;
    // No rule allows it: the command waits for the operator.
    send(&f, s, &marker("claude_code", &format!("curl -H 'Authorization: Bearer {SECRET}' x"))).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let approvals = loop {
        let a = f
            .client
            .call::<ApprovalsList>(ApprovalsListParams { session_id: Some(s), ..Default::default() })
            .await
            .unwrap()
            .approvals;
        if !a.is_empty() {
            break a;
        }
        assert!(tokio::time::Instant::now() < deadline, "no approval appeared");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let served = serde_json::to_string(&approvals).unwrap();
    assert!(!served.contains(SECRET), "{served}");
    assert!(served.contains(MARK), "{served}");
    let ledger = ledger(&f, s).await;
    assert_eq!(ledger.commands.len(), 1);
    assert_eq!(ledger.commands[0].status, "running", "a call waiting for approval is still open");
    assert!(!serde_json::to_string(&ledger).unwrap().contains(SECRET));
    assert!(!all_events_text(&f).await.contains(SECRET));
    // The approval row and its policy evaluation are stored redacted too.
    assert!(!contains(&persisted_bytes(f.core.dir.path()), SECRET), "the secret reached Core's files");
}

#[tokio::test]
async fn the_ledger_is_the_same_after_a_restart() {
    let mut f = fixture().await;
    let cmd = "echo after-restart";
    allow_test_command(&f.client, f.project_id, cmd).await;
    let s = start(&f, "codex").await;
    send(&f, s, &marker("codex", cmd)).await;
    let before = finished(&f, s, 1).await;
    f.core.restart().await;
    let (client, _rx) = f.core.connect().await;
    f.client = client;
    let after = ledger(&f, s).await;
    assert_eq!(before.commands, after.commands);
    assert_eq!(after.commands[0].output.as_deref(), Some("after-restart\n"));
}
