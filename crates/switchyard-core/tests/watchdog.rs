#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The stuck-work watchdog (ADR 0045) end to end, with short limits.

mod common;

use std::time::Duration;

use common::{TestCore, git_repo};
use serde_json::{Value, json};
use switchyard_client::CoreClient;
use switchyard_protocol::methods::{
    ApprovalDecision, ApprovalsDecide, ApprovalsDecideParams, ApprovalsList, ApprovalsListParams, EventsList,
    EventsListParams, PoliciesSetAutoMode, PoliciesSetAutoModeParams, ProjectsAdd, ProjectsAddParams,
    TasksCreate, TasksCreateParams, WatchdogList, WatchdogListParams, WorkflowsStart, WorkflowsStartParams,
};
use switchyard_protocol::model::{ApprovalStatus, RoleBinding, RoleBindingsPatch, StuckItem, TaskKind};

fn script(spec: &Value) -> String {
    let hex: String = spec.to_string().bytes().map(|b| format!("{b:02x}")).collect();
    format!("[fake:report:{hex}]")
}

async fn stuck(c: &CoreClient) -> Vec<StuckItem> {
    c.call::<WatchdogList>(WatchdogListParams {}).await.unwrap().items
}

async fn wait_until<F: Fn(&[StuckItem]) -> bool>(c: &CoreClient, what: &str, pred: F) -> Vec<StuckItem> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let items = stuck(c).await;
        if pred(&items) {
            return items;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}: {items:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn an_unanswered_approval_is_reported_and_cleared_once_decided() {
    let core = TestCore::start_with(|c| {
        c.watchdog_interval = Duration::from_millis(200);
        c.watchdog_limits.approval_wait_ms = 0;
    })
    .await;
    let (c, _rx) = core.connect().await;
    let repo = git_repo(core.dir.path(), "watchdog-repo");
    let project =
        c.call::<ProjectsAdd>(ProjectsAddParams { path: repo.display().to_string() }).await.unwrap().project;
    let spec = json!({
        "investigate": { "report": { "type": "findings", "summary": "found" } },
        "implement": { "tool": "write:feature.txt", "report": { "type": "implementation", "summary": "done" } },
    });
    let task = c
        .call::<TasksCreate>(TasksCreateParams {
            project_id: project.id,
            title: "Add the feature".into(),
            description: Some(script(&spec)),
            kind: Some(TaskKind::Implementation),
            priority: None,
            acceptance_criteria: vec![],
            depends_on: vec![],
            parent_task_id: None,
            publish: true,
        })
        .await
        .unwrap()
        .task
        .id;
    let claude = || Some(RoleBinding { provider: "claude_code".into(), model: None });
    c.call::<WorkflowsStart>(WorkflowsStartParams {
        task_id: task,
        overrides: RoleBindingsPatch {
            investigate: claude(),
            implement: claude(),
            review: claude(),
            correct: None,
        },
        workspace_id: None,
        definition: None,
        lead: None,
    })
    .await
    .unwrap();

    let items = wait_until(&c, "the waiting approval", |i| {
        i.iter().any(|x| x.task_id == task && x.code == "approval_waiting")
    })
    .await;
    let item = items.iter().find(|x| x.task_id == task).unwrap();
    assert_eq!(item.kind, "workflow");
    assert!(item.session_id.is_some(), "the open step's session, to open it");
    assert_eq!(item.remedy_applied, None, "nothing automatic for a waiting approval");

    let pending = c
        .call::<ApprovalsList>(ApprovalsListParams {
            status: Some(ApprovalStatus::Pending),
            ..Default::default()
        })
        .await
        .unwrap()
        .approvals;
    c.call::<ApprovalsDecide>(ApprovalsDecideParams {
        approval_id: pending[0].id,
        decision: ApprovalDecision::Deny,
        note: None,
    })
    .await
    .unwrap();
    wait_until(&c, "the finding to clear", |i| {
        !i.iter().any(|x| x.task_id == task && x.code == "approval_waiting")
    })
    .await;

    let events = c
        .call::<EventsList>(EventsListParams {
            task_id: Some(task),
            after_seq: Some(0),
            limit: Some(1000),
            event_types: vec!["task.stuck_changed".into()],
            ..Default::default()
        })
        .await
        .unwrap()
        .events;
    assert!(events.iter().any(|e| e.payload["code"] == "approval_waiting"), "journaled when found");
    assert!(events.iter().any(|e| e.payload["code"].is_null()), "journaled when cleared");
}

/// ADR 0054: an agent running a long command shows no activity, but it is not
/// silent. With a 300 ms silence limit, a 4-second command is never reported as
/// `silent_agent`; past `long_command_ms` it is named as a long command (no
/// automatic remedy), and the finding clears when the command ends.
#[tokio::test]
async fn a_long_running_command_is_named_but_never_called_silent() {
    let core = TestCore::start_with(|c| {
        c.watchdog_interval = Duration::from_millis(100);
        c.watchdog_limits.silent_ms = 300;
        c.watchdog_limits.long_command_ms = 1_500;
    })
    .await;
    let (c, _rx) = core.connect().await;
    let repo = git_repo(core.dir.path(), "watchdog-long");
    let project =
        c.call::<ProjectsAdd>(ProjectsAddParams { path: repo.display().to_string() }).await.unwrap().project;
    c.call::<PoliciesSetAutoMode>(PoliciesSetAutoModeParams {
        project_id: project.id,
        enabled: true,
        expected_revision: 0,
    })
    .await
    .unwrap();
    let spec = json!({
        "investigate": { "report": { "type": "findings", "summary": "found" } },
        "implement": { "tools": [r#"tool:Bash|{"command": "sleep 4000"}"#], "report": { "type": "implementation", "summary": "done" } },
        "review": { "report": { "type": "review", "result": "approved", "summary": "fine" } },
    });
    let task = c
        .call::<TasksCreate>(TasksCreateParams {
            project_id: project.id,
            title: "Run the slow suite".into(),
            description: Some(script(&spec)),
            kind: Some(TaskKind::Implementation),
            priority: None,
            acceptance_criteria: vec![],
            depends_on: vec![],
            parent_task_id: None,
            publish: true,
        })
        .await
        .unwrap()
        .task
        .id;
    let claude = || Some(RoleBinding { provider: "claude_code".into(), model: None });
    c.call::<WorkflowsStart>(WorkflowsStartParams {
        task_id: task,
        overrides: RoleBindingsPatch {
            investigate: claude(),
            implement: claude(),
            review: claude(),
            correct: None,
        },
        workspace_id: None,
        definition: None,
        lead: None,
    })
    .await
    .unwrap();
    let items = wait_until(&c, "the long command", |i| {
        i.iter().any(|x| x.task_id == task && x.code == "long_command")
    })
    .await;
    let item = items.iter().find(|x| x.task_id == task).unwrap();
    assert!(item.detail.contains("`sleep 4000` is still running"), "{}", item.detail);
    assert_eq!(item.remedy_applied, None, "nothing automatic for a long command");
    wait_until(&c, "the command to end", |i| {
        !i.iter().any(|x| x.task_id == task && x.code == "long_command")
    })
    .await;
    let events = c
        .call::<EventsList>(EventsListParams {
            task_id: Some(task),
            after_seq: Some(0),
            limit: Some(1000),
            event_types: vec!["task.stuck_changed".into()],
            ..Default::default()
        })
        .await
        .unwrap()
        .events;
    let codes: Vec<String> = events.iter().map(|e| e.payload["code"].to_string()).collect();
    assert!(codes.iter().any(|c| c == "\"long_command\""), "{codes:?}");
    let first_long = codes.iter().position(|c| c == "\"long_command\"").unwrap();
    assert!(
        !codes[..first_long].iter().any(|c| c == "\"silent_agent\""),
        "the running command was called silent before it was named: {codes:?}"
    );
}
