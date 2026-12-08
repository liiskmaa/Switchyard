//! Milestone 8.3: agent organizations (ADRs 0035–0036) through the fake CLIs.
//!
//! The fakes follow scripts: supervisor turns answer with the directive the
//! script gives, workers run the script's tools and report. These tests prove
//! Switchyard's machinery — creation of agents and subtasks, supervision
//! checkpoints with Core-verified evidence, interruption of out-of-scope work,
//! corrections delivered at the next turn, a multi-level hierarchy, limits,
//! the review gate and the hand-over to M7 delivery. They do not show actual
//! model collaboration: the fakes' "decisions" are scripted.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use serde_json::{Value, json};
use switchyard_client::CoreClient;
use switchyard_protocol::methods::{
    EventsList, EventsListParams, IntegrationIdParams, IntegrationsApprove, IntegrationsApproveParams,
    IntegrationsCommitWorkspace, IntegrationsCommitWorkspaceParams, IntegrationsGet, OrganizationsAnswer,
    OrganizationsAnswerParams, OrganizationsGet, OrganizationsSetSettings, OrganizationsSetSettingsParams,
    OrganizationsSettings, PoliciesCreate, PoliciesCreateParams, PoliciesSetAutoMode,
    PoliciesSetAutoModeParams, ProjectIdParams, ProjectsAdd, ProjectsAddParams, TaskDetail, TaskIdParams,
    TasksCreate, TasksCreateParams, TasksGet, WorkflowsStart, WorkflowsStartParams,
};
use switchyard_protocol::model::{
    OperationCategory, OrganizationInfo, PolicyConditions, PolicyDecision, RoleBinding, TaskKind, TaskStatus,
};
use uuid::Uuid;

use common::{TestCore, git_repo};

struct Fixture {
    core: TestCore,
    client: CoreClient,
    project_id: Uuid,
    repo: std::path::PathBuf,
}

async fn fixture() -> Fixture {
    fixture_with(|_| {}).await
}

async fn fixture_with(config: impl FnOnce(&mut switchyard_core::CoreConfig)) -> Fixture {
    let core = TestCore::start_with(config).await;
    let (client, _rx) = core.connect().await;
    let repo = git_repo(core.dir.path(), "org-repo");
    let project = client
        .call::<ProjectsAdd>(ProjectsAddParams { path: repo.display().to_string() })
        .await
        .unwrap()
        .project;
    // In-scope writes need no approval; anything else still asks.
    for (category, prefix) in [
        (OperationCategory::FileWrite, "src"),
        (OperationCategory::FileEdit, "src"),
        (OperationCategory::FileDelete, "src"),
        (OperationCategory::FileWrite, "docs"),
    ] {
        client
            .call::<PoliciesCreate>(PoliciesCreateParams {
                project_id: project.id,
                workspace_id: None,
                category,
                decision: PolicyDecision::Allow,
                conditions: PolicyConditions { path_prefix: Some(prefix.into()), command: None },
                description: format!("agents may change {prefix}/"),
                enabled: None,
            })
            .await
            .unwrap();
    }
    Fixture { core, client, project_id: project.id, repo }
}

fn hex(v: &Value) -> String {
    v.to_string().bytes().map(|b| format!("{b:02x}")).collect()
}

fn script(spec: &Value) -> String {
    format!("[fake:report:{}]", hex(spec))
}

/// A supervisor turn answering with this directive.
fn directive(d: Value) -> Value {
    json!({ "text": format!("Checked the work.\n\n```switchyard-org\n{d}\n```") })
}

fn implementation(summary: &str, files: &[&str]) -> Value {
    json!({ "type": "implementation", "summary": summary, "changed_files": files,
            "acceptance": [{ "criterion": "src/greet.txt greets", "met": true }] })
}

/// The demo scenario (also used in the desktop demonstration).
pub fn scenario() -> String {
    let coder = json!({ "implement": [
        // Turn 1 starts an out-of-scope file: Switchyard interrupts it.
        { "tools": ["write:src/greet.txt", "write:scratch.txt"], "report": implementation("Added the greeting", &["src/greet.txt"]) },
        // Turn 2, after the lead's correction.
        { "tool": "edit:src/greet.txt", "report": implementation("Greeting in Estonian, only in src/", &["src/greet.txt"]) },
    ]});
    let writer = json!({ "implement": [
        { "tool": "write:docs/greet.md", "report": implementation("Documented the greeting", &["docs/greet.md"]) },
    ]});
    let reviewer = json!({ "review": [
        { "report": { "type": "review", "summary": "The greeting and its documentation are correct.", "result": "approved",
            "acceptance": [{ "criterion": "Greets in Estonian", "met": true }] } },
    ]});
    let docs_lead = json!({ "supervise": [
        directive(json!({ "summary": "One writer is enough for the API documentation.",
            "agents": [{ "key": "writer", "title": "API documentation writer", "kind": "specialist",
                "responsibility": "Write the greeting's documentation", "scope": ["docs"], "capabilities": ["documentation"],
                "provider": "claude_code" }],
            "tasks": [{ "key": "api-docs", "title": "Document the greeting", "work": "documentation", "owner": "writer",
                "description": format!("Write docs/greet.md. {}", script(&writer)),
                "acceptance": ["docs/greet.md describes the greeting"] }] })),
        directive(json!({ "summary": "The documentation is accurate.",
            "assessments": [{ "task": "api-docs", "verdict": "accept", "evidence": "Read docs/greet.md." }] })),
        directive(json!({ "summary": "Documentation complete. Outstanding: none.", "done": true })),
    ]});
    let lead = json!({ "supervise": [
        // L1: plan.
        directive(json!({ "summary": "A small change: one implementation specialist.",
            "agents": [{ "key": "impl", "title": "Implementation specialist", "kind": "specialist",
                "responsibility": "Implement the greeting", "scope": ["src"], "capabilities": ["coding"], "provider": "codex" }],
            "tasks": [{ "key": "code", "title": "Implement the greeting", "work": "implementation", "owner": "impl",
                "description": format!("Create src/greet.txt. {}", script(&coder)),
                "acceptance": ["src/greet.txt greets in Estonian"] }],
            "context": [{ "kind": "decision", "status": "decided", "text": "The greeting lives in src/greet.txt." }] })),
        // L2: the interrupted out-of-scope turn.
        directive(json!({ "summary": "scratch.txt is outside the agreed scope.",
            "assessments": [{ "task": "code", "verdict": "correct",
                "instructions": "Keep every change inside src/. Do not create scratch.txt; finish src/greet.txt.",
                "evidence": "Switchyard observed the write to scratch.txt and interrupted the turn." }] })),
        // L3: accept, then grow the organization.
        directive(json!({ "summary": "The implementation meets its criteria. Documentation and an independent review next.",
            "assessments": [{ "task": "code", "verdict": "accept", "evidence": "Read src/greet.txt; only src/ changed." }],
            "agents": [
                { "key": "docs-lead", "title": "Documentation supervisor", "kind": "supervisor",
                  "responsibility": "Deliver the documentation", "scope": ["docs"], "capabilities": ["documentation"], "provider": "claude_code" },
                { "key": "reviewer", "title": "Independent reviewer", "kind": "specialist",
                  "responsibility": "Review the final result", "capabilities": ["review"], "provider": "claude_code" }],
            "tasks": [
                { "key": "docs", "title": "Document the greeting", "work": "coordination", "owner": "docs-lead",
                  "description": format!("Organize the documentation. {}", script(&docs_lead)), "depends_on": ["code"],
                  "acceptance": ["The greeting is documented in docs/"] },
                { "key": "review", "title": "Review the final result", "work": "review", "owner": "reviewer",
                  "description": format!("Review src/ and docs/. {}", script(&reviewer)), "depends_on": ["docs"],
                  "acceptance": ["The objective's criteria are met"] }],
            "context": [{ "kind": "risk", "text": "The greeting is not tested automatically." }] })),
        // L4: the documentation supervisor reports its scope.
        directive(json!({ "summary": "Documentation accepted.",
            "assessments": [{ "task": "docs", "verdict": "accept", "evidence": "docs/greet.md exists and matches." }] })),
        // L5: the review.
        directive(json!({ "summary": "The independent review approved.",
            "assessments": [{ "task": "review", "verdict": "accept" }] })),
        // L6: everything is finished.
        directive(json!({ "summary": "The greeting is implemented, documented and reviewed. Outstanding: no automated test.", "done": true })),
    ]});
    format!("Greet users in Estonian. {}", script(&lead))
}

async fn create_task(f: &Fixture, description: String) -> Uuid {
    f.client
        .call::<TasksCreate>(TasksCreateParams {
            project_id: f.project_id,
            title: "Greet users in Estonian".into(),
            description: Some(description),
            kind: Some(TaskKind::Implementation),
            priority: None,
            acceptance_criteria: vec!["Greets in Estonian".into(), "Documented".into()],
            depends_on: vec![],
            parent_task_id: None,
            publish: true,
        })
        .await
        .unwrap()
        .task
        .id
}

async fn start(f: &Fixture, task: Uuid) {
    f.client
        .call::<WorkflowsStart>(WorkflowsStartParams {
            task_id: task,
            overrides: Default::default(),
            workspace_id: None,
            definition: Some("organization".into()),
            lead: Some(RoleBinding { provider: "codex".into(), model: None }),
        })
        .await
        .unwrap();
}

async fn org(f: &Fixture, task: Uuid) -> OrganizationInfo {
    f.client.call::<OrganizationsGet>(TaskIdParams { task_id: task }).await.unwrap().organization.unwrap()
}

async fn detail(f: &Fixture, id: Uuid) -> TaskDetail {
    f.client.call::<TasksGet>(TaskIdParams { task_id: id }).await.unwrap()
}

async fn wait_org(
    f: &Fixture,
    task: Uuid,
    what: &str,
    pred: impl Fn(&OrganizationInfo, &TaskDetail) -> bool,
) -> (OrganizationInfo, TaskDetail) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    loop {
        let (o, d) = (org(f, task).await, detail(f, task).await);
        if pred(&o, &d) {
            return (o, d);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}: status {} ({:?}); activity {:?}; tasks {:?}; context {:?}",
            o.status,
            o.reason,
            o.activity,
            o.tasks.iter().map(|t| (&t.key, &t.state)).collect::<Vec<_>>(),
            o.context.iter().rev().take(6).map(|c| (&c.kind, &c.text)).collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn events(f: &Fixture, prefix: &str) -> Vec<Value> {
    f.client
        .call::<EventsList>(EventsListParams { limit: Some(1000), ..Default::default() })
        .await
        .unwrap()
        .events
        .into_iter()
        .filter(|e| e.event_type.starts_with(prefix))
        .map(|e| json!({ "type": e.event_type, "payload": e.payload }))
        .collect()
}

#[tokio::test]
async fn a_dynamic_organization_supervises_corrects_and_delivers() {
    let f = fixture().await;
    let task = create_task(&f, scenario()).await;
    start(&f, task).await;

    // The lead planned one specialist; Core chose the provider it asked for and says why.
    let (o, _) = wait_org(&f, task, "the delivery stage", |_, d| {
        d.workflow.as_ref().is_some_and(|w| {
            w.stage.as_deref() == Some("delivery") && w.delivery.as_deref() == Some("needs_commit")
        })
    })
    .await;
    let keys: Vec<&str> = o.agents.iter().map(|a| a.key.as_str()).collect();
    assert_eq!(keys, ["lead", "impl", "docs-lead", "reviewer", "writer"]);
    let writer = o.agents.iter().find(|a| a.key == "writer").unwrap();
    assert_eq!(
        (writer.depth, writer.reports_to.as_deref()),
        (3, Some("docs-lead")),
        "three levels of reporting"
    );
    assert!(
        o.agents.iter().find(|a| a.key == "impl").unwrap().selection.contains("requested by its supervisor")
    );
    assert!(
        o.tasks.iter().all(|t| t.state == "accepted"),
        "{:?}",
        o.tasks.iter().map(|t| (&t.key, &t.state)).collect::<Vec<_>>()
    );
    assert_eq!(o.status, "done");
    assert!(o.final_summary.as_deref().unwrap().contains("Outstanding"));

    // The out-of-scope write was interrupted before it happened, and corrected.
    let workspace = f
        .core
        .dir
        .path()
        .join("data")
        .join("workspaces")
        .join(f.project_id.to_string())
        .join(o.workspace_id.to_string());
    assert!(!workspace.join("scratch.txt").exists(), "the out-of-scope file was never written");
    let greet = std::fs::read_to_string(workspace.join("src/greet.txt")).unwrap();
    assert!(greet.contains("edited by fake codex"), "the correction turn ran: {greet}");
    assert!(workspace.join("docs/greet.md").exists());
    let observed = events(&f, "organization.observed").await;
    assert!(
        observed.iter().any(|e| e["payload"]["interrupted"] == true
            && e["payload"]["text"].as_str().unwrap().contains("scratch.txt")),
        "{observed:?}"
    );
    let assessed = events(&f, "organization.assessed").await;
    assert!(assessed.iter().any(|e| e["payload"]["verdict"] == "correct" && e["payload"]["key"] == "code"));
    let work = events(&f, "organization.work_started").await;
    let corrected = work
        .iter()
        .find(|e| {
            e["payload"]["key"] == "code" && !e["payload"]["instructions"].as_array().unwrap().is_empty()
        })
        .unwrap();
    assert!(corrected["payload"]["instructions"][0].as_str().unwrap().contains("inside src/"));

    // Shared context: verified observations from Core, decided decisions, labelled claims.
    assert!(
        o.context.iter().any(|c| c.kind == "observation" && c.status == "verified" && c.source == "core")
    );
    assert!(
        o.context.iter().any(|c| c.kind == "decision" && c.status == "decided" && c.source == "agent:lead")
    );
    assert!(o.context.iter().any(|c| c.kind == "deliverable" && c.status == "claim"));
    assert!(o.context.iter().any(|c| c.kind == "objective" && c.status == "verified"));

    // Subtasks are M6 tasks: created by Core from the supervisor's directive, completed on acceptance.
    let code = o.tasks.iter().find(|t| t.key == "code").unwrap().task_id.unwrap();
    let code_detail = detail(&f, code).await;
    assert_eq!(code_detail.task.status, TaskStatus::Completed);
    assert_eq!(code_detail.task.parent_task_id, Some(task));
    let step_keys: Vec<_> = code_detail.assignments.iter().map(|a| a.step_key.clone().unwrap()).collect();
    assert_eq!(step_keys, ["org:code#1", "org:code#2"]);
    // The specialist's context named its supervisor, its scope and the instruction.
    let ctx = code_detail.assignments[1].context.clone().unwrap();
    assert_eq!(ctx["organization"]["scope"], json!(["src"]));
    assert!(ctx["organization"]["instructions"][0].as_str().unwrap().contains("inside src/"));
    assert!(ctx["organization"]["supervisor"].as_str().unwrap().contains("Lead supervisor"));

    // The objective in full is a file in the workspace that every role is
    // pointed to, and that Git ignores: it is never part of the change.
    assert_eq!(ctx["organization"]["objective_file"], ".switchyard/objective.md");
    let objective = std::fs::read_to_string(workspace.join(".switchyard/objective.md")).unwrap();
    assert!(objective.contains("# Greet users in Estonian") && objective.contains("- Greets in Estonian"));
    assert!(objective.contains(&scenario()), "the user's description, word for word");
    let prompts = events(&f, "agent.turn_started").await;
    let unpointed: Vec<String> = prompts
        .iter()
        .filter_map(|e| e["payload"]["prompt"].as_str())
        .filter(|p| p.contains("You are a supervisor") && !p.contains("`.switchyard/objective.md`"))
        .map(|p| p.chars().take(600).collect())
        .collect();
    assert!(unpointed.is_empty(), "every supervision prompt points to the file: {unpointed:#?}");

    // Delivery stays with the user: commit, then approve the exact commits.
    let d = detail(&f, task).await;
    assert_eq!(d.task.status, TaskStatus::AwaitingReview);
    let integration = d.workflow.as_ref().unwrap().integration_id.unwrap();
    f.client
        .call::<IntegrationsCommitWorkspace>(IntegrationsCommitWorkspaceParams {
            integration_id: integration,
            message: "Greet in Estonian".into(),
        })
        .await
        .unwrap();
    wait_org(&f, task, "awaiting approval", |_, d| {
        d.workflow.as_ref().is_some_and(|w| w.delivery.as_deref() == Some("awaiting_approval"))
    })
    .await;
    let i = f
        .client
        .call::<IntegrationsGet>(IntegrationIdParams { integration_id: integration })
        .await
        .unwrap()
        .integration;
    f.client
        .call::<IntegrationsApprove>(IntegrationsApproveParams {
            integration_id: integration,
            source_commit: i.source_commit.clone(),
            target_commit: i.target_commit.clone(),
        })
        .await
        .unwrap();
    wait_org(&f, task, "delivered", |_, d| d.task.status == TaskStatus::Completed).await;
    let (_, d) = wait_org(&f, task, "the delivered workflow", |_, d| {
        d.workflow.as_ref().is_some_and(|w| w.status == "delivered")
    })
    .await;
    assert_eq!(d.workflow.unwrap().definition, "organization");
    assert!(f.repo.join("src/greet.txt").exists(), "M7 moved the target checkout");
    assert!(!f.repo.join(".switchyard").exists(), "the objective file was not delivered");
}

/// The real-run failure of 2026-12-07: an invalid context entry rejected the lead's whole directive,
/// and its fresh next session could not see what it had sent. Now the next prompt carries the rejected
/// block and the exact error, and the corrected directive applies once. (A finding sent as `decided`,
/// the original case, is recorded as a claim since the 2026-12-08 benchmark; `superseded` is refused.)
#[tokio::test]
async fn a_rejected_directive_is_shown_to_the_next_fresh_lead_session_and_corrected_once() {
    let f = fixture().await;
    let plan = |status: &str| {
        directive(json!({ "summary": "One specialist",
            "agents": [{ "key": "impl", "title": "Implementer", "kind": "specialist", "responsibility": "Code",
                "scope": ["src"], "capabilities": ["coding"] }],
            "tasks": [{ "key": "code", "title": "Write it", "work": "implementation", "owner": "impl",
                "acceptance": ["It works"] }],
            "context": [{ "kind": "finding", "text": "REVIEW-RESULT-7 checked already", "status": status }] }))
    };
    let lead = json!({ "supervise": [
        plan("superseded"),
        plan("claim"),
        directive(json!({ "summary": "Stop here.", "escalate": { "to": "user", "question": "Stop?" } })),
    ]});
    let task = create_task(&f, format!("Small change. {}", script(&lead))).await;
    start(&f, task).await;
    let (o, _) =
        wait_org(&f, task, "the corrected plan", |o, _| o.tasks.iter().any(|t| t.key == "code")).await;

    let rejected = events(&f, "organization.directive_rejected").await;
    assert_eq!(rejected.len(), 1);
    let error = rejected[0]["payload"]["error"].as_str().unwrap();
    assert!(
        error.contains("context entry 1 (kind \"finding\"): status \"superseded\" is not sent"),
        "{error}"
    );
    // The corrected directive applied exactly once: one agent, one task, one finding, as a claim.
    assert_eq!(o.agents.iter().filter(|a| a.key == "impl").count(), 1);
    assert_eq!(o.tasks.iter().filter(|t| t.key == "code").count(), 1);
    let findings: Vec<_> = o.context.iter().filter(|c| c.text.contains("REVIEW-RESULT-7")).collect();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].status, "claim");

    // The second lead turn (a fresh session, ADR 0059) received the rejection and the block, whole,
    // as the fake saved its prompt.
    let prompts = supervision_prompts(task);
    assert!(prompts.len() >= 2);
    let retry = &prompts[1];
    let at = retry
        .find("was REJECTED and nothing in it was applied")
        .expect("the rejection reaches the next turn");
    let shown = &retry[at..];
    assert!(shown.contains(error) || shown.contains("status \"superseded\" is not sent"), "{shown}");
    assert!(shown.contains("REVIEW-RESULT-7 checked already"), "the rejected block itself: {shown}");
    assert!(!prompts[0].contains("REJECTED"), "the first turn had nothing rejected");
    // The project requires a review (the default): the lead knows before it plans.
    assert!(prompts[0].contains("## Before delivery"), "{}", prompts[0]);
}

/// ADR 0059 addendum: a lead turn that dies before it sends a directive leaves its
/// work in Core's journal; the next fresh lead session gets Switchyard's record of
/// it (completed, failed and unfinished commands with exit codes and output ends,
/// the files it read, its own text marked unverified), merged and deduplicated over
/// two such turns, bounded, and nothing in it is rerun or applied.
#[tokio::test]
async fn an_interrupted_lead_turn_is_continued_by_the_next_fresh_session() {
    let f = fixture().await;
    // Shell runs without approval (the lead's session is read-only either way).
    f.client
        .call::<PoliciesSetAutoMode>(PoliciesSetAutoModeParams {
            project_id: f.project_id,
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    let bash = |c: &str| format!("tool:Bash|{}", json!({ "command": c }));
    let read = r#"tool:Read|{"file_path": "$CWD/README.md"}"#.to_owned();
    let lead = json!({ "supervise": [
        { "tools": [read.clone(), read.clone(), bash("echo RESULT-OK-42"), bash("failout 4 3 BAD-77"),
            format!("started:Bash|{}", json!({ "command": "cargo build --release" }))],
          "text": "LEAD-NOTE-A: README read; BAD-77 needs a fix.", "crash": true },
        { "tools": [bash("echo RESULT-OK-42"), read.clone()], "text": "LEAD-NOTE-B: still checking.", "crash": true },
        directive(json!({ "summary": "Stop here.", "escalate": { "to": "user", "question": "Stop?" } })),
    ]});
    let task = create_task(&f, format!("Small change. {}", script(&lead))).await;
    // A Claude lead: the fake Claude plays a turn that dies mid-way.
    f.client
        .call::<WorkflowsStart>(WorkflowsStartParams {
            task_id: task,
            overrides: Default::default(),
            workspace_id: None,
            definition: Some("organization".into()),
            lead: Some(RoleBinding { provider: "claude_code".into(), model: None }),
        })
        .await
        .unwrap();
    // Each interrupted turn waits for Resume (the user's, or the diagnostician's).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    let o = loop {
        let o = org(&f, task).await;
        if o.question.is_some() {
            break o;
        }
        if o.status == "waiting" {
            let _ = f
                .client
                .call::<switchyard_protocol::methods::WorkflowsResume>(TaskIdParams { task_id: task })
                .await;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out: {} {:?}", o.status, o.reason);
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(o.question.unwrap().contains("Stop?"));

    let prompts = supervision_prompts(task);
    assert_eq!(prompts.len(), 3, "three fresh lead sessions");
    assert!(!prompts[0].contains("Switchyard's record of what"), "the first turn had nothing to recover");
    // The second session sees the first turn's record.
    let second = &prompts[1];
    let at =
        second.find("Your previous supervision turn ended before Switchyard accepted").expect("recovery");
    let r = &second[at..second[at..].find("\n## ").map_or(second.len(), |e| at + e)];
    assert!(r.contains("- completed: `echo RESULT-OK-42`") && r.contains("| RESULT-OK-42"), "{r}");
    assert!(r.contains("- FAILED: `failout 4 3 BAD-77` (exit 4") && r.contains("| BAD-77"), "{r}");
    assert!(r.contains("NO RECORDED END (interrupted: it may have run partly or fully; side effects unknown): `cargo build --release`"), "{r}");
    assert_eq!(r.matches("README.md").count(), 1, "a file read twice is listed once: {r}");
    assert!(r.contains("Files read: README.md"), "{r}");
    assert!(r.contains("UNVERIFIED") && r.contains("> LEAD-NOTE-A"), "{r}");
    assert!(r.contains("Switchyard reran nothing"), "{r}");

    // The third session sees both turns, merged: each command once, with its latest run.
    let third = &prompts[2];
    let at = third.find("Your previous 2 supervision turns ended").expect("both turns");
    let r = &third[at..third[at..].find("\n## ").map_or(third.len(), |e| at + e)];
    assert_eq!(r.matches("`echo RESULT-OK-42`").count(), 1, "{r}");
    assert!(r.contains("run 2 times"), "{r}");
    assert_eq!(r.matches("README.md").count(), 1, "{r}");
    assert!(r.contains("`cargo build --release`") && r.contains("`failout 4 3 BAD-77`"), "{r}");
    assert!(r.contains("> LEAD-NOTE-A") && r.contains("> LEAD-NOTE-B"), "{r}");
    assert!(r.len() <= switchyard_tasks::organization::recovery::RECOVERY_BUDGET, "{}", r.len());
    // Nothing was rerun: each command ran exactly as often as the lead ran it.
    let started: Vec<String> = events(&f, "agent.tool_started")
        .await
        .iter()
        .filter_map(|e| e["payload"]["command"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(started.iter().filter(|c| *c == "echo RESULT-OK-42").count(), 2, "{started:?}");
    assert_eq!(started.iter().filter(|c| *c == "cargo build --release").count(), 1, "{started:?}");
}

/// Context v12 (2026-12-08): a team member's next turn on a task is a fresh
/// session, not a resumed one whose history grows every turn; Core hands it
/// its earlier turn's record (commands with results, files changed, its own
/// text as unverified) and points it at the workspace.
#[tokio::test]
async fn a_members_next_turn_is_a_fresh_session_with_its_earlier_turn_recorded() {
    let f = fixture().await;
    f.client
        .call::<PoliciesSetAutoMode>(PoliciesSetAutoModeParams {
            project_id: f.project_id,
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    let bash = |c: &str| format!("tool:Bash|{}", json!({ "command": c }));
    let coder = json!({ "implement": [
        { "tools": ["write:src/greet.txt", bash("echo IMPL-CHECK-OK")],
          "report": implementation("MEMBER-NOTE-1: greeting written", &["src/greet.txt"]) },
        { "report": implementation("Corrected", &["src/greet.txt"]) },
    ]});
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One implementer.",
            "agents": [{ "key": "impl", "title": "Implementer", "kind": "specialist", "responsibility": "Code",
                "scope": ["src"], "capabilities": ["coding"], "provider": "claude_code" }],
            "tasks": [{ "key": "code", "title": "Write it", "work": "implementation", "owner": "impl", "scope": ["src"],
                "description": format!("Create src/greet.txt. {}", script(&coder)), "acceptance": ["It greets"] }] })),
        directive(json!({ "summary": "One more detail.",
            "assessments": [{ "task": "code", "verdict": "correct", "instructions": "Add a second line.",
                "evidence": "Read src/greet.txt.", "refs": ["src/greet.txt", "src/missing.rs"] }] })),
        directive(json!({ "summary": "Stop here.", "escalate": { "to": "user", "question": "Stop?" } })),
    ]});
    let task = create_task(&f, format!("Small change. {}", script(&lead))).await;
    start(&f, task).await;
    let (o, _) = wait_org(&f, task, "the escalation", |o, _| o.question.is_some()).await;
    let code = o.tasks.iter().find(|t| t.key == "code").unwrap().task_id.unwrap();

    // Two turns, two sessions: the second was started, not resumed.
    let started: Vec<Value> = events(&f, "task.assignment_started").await;
    let ours: Vec<&Value> = started.iter().filter(|e| e["payload"]["access"] == "write").collect();
    assert_eq!(ours.len(), 2, "{ours:?}");
    assert_ne!(ours[0]["payload"]["session_id"], ours[1]["payload"]["session_id"]);
    assert!(ours.iter().all(|e| e["payload"]["resumed"] == false));

    let dir = std::env::temp_dir().join("switchyard-fake-report");
    let first = std::fs::read_to_string(dir.join(format!("{code}-implement-0.prompt"))).unwrap();
    let second = std::fs::read_to_string(dir.join(format!("{code}-implement-1.prompt"))).unwrap();
    assert!(!first.contains("## Your earlier turns on this task"), "a first turn has none");
    let at = second.find("## Your earlier turns on this task").expect("the earlier turn's record");
    let r = &second[at..];
    assert!(
        r.contains(
            "You worked on this task before, in an earlier turn that ended (reported: implementation)"
        ),
        "{r}"
    );
    assert!(r.contains("- completed: `echo IMPL-CHECK-OK`") && r.contains("| IMPL-CHECK-OK"), "{r}");
    assert!(r.contains("Files changed: src/greet.txt"), "{r}");
    assert!(r.contains("UNVERIFIED") && r.contains("MEMBER-NOTE-1"), "{r}");
    assert!(r.contains("git diff"), "{r}");
    assert!(second.contains("Add a second line."), "the supervisor's instructions still lead");
    // The code the lead named is in the context, read by Core; a missing file is said.
    let at = second.find("## Code your supervisor pointed you to").expect("the named code");
    let code_section = &second[at..];
    assert!(
        code_section.contains("### src/greet.txt:1-1")
            && code_section.contains("    1 written by fake claude"),
        "{code_section}"
    );
    assert!(code_section.contains("### src/missing.rs\n(not found in the workspace)"), "{code_section}");
    assert!(!first.contains("## Code your supervisor pointed you to"), "the plan named none");
    assert!(r.len() <= switchyard_tasks::organization::recovery::RECOVERY_BUDGET + 64, "{}", r.len());
}

/// 2026-12-08: a small task the lead marks `auto_accept` is accepted by Core from
/// a clean report (complete, in scope, commands run with none failed, every
/// criterion claimed met): the lead's next turn is about the finished scope, not
/// a review of that report.
#[tokio::test]
async fn a_clean_report_on_an_auto_accept_task_needs_no_lead_review_turn() {
    let f = fixture().await;
    f.client
        .call::<PoliciesSetAutoMode>(PoliciesSetAutoModeParams {
            project_id: f.project_id,
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    let coder = json!({ "implement": [
        { "tools": ["write:src/greet.txt", format!("tool:Bash|{}", json!({ "command": "echo CHECKED" }))],
          "report": implementation("Greeting written and checked", &["src/greet.txt"]) },
    ]});
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "A small change.",
            "agents": [{ "key": "impl", "title": "Implementer", "kind": "specialist", "responsibility": "Code",
                "scope": ["src"], "capabilities": ["coding"], "provider": "claude_code" }],
            "tasks": [{ "key": "code", "title": "Write it", "work": "implementation", "owner": "impl", "scope": ["src"],
                "description": format!("Create src/greet.txt. {}", script(&coder)), "acceptance": ["src/greet.txt greets"],
                "auto_accept": true }] })),
        directive(json!({ "summary": "Stop here.", "escalate": { "to": "user", "question": "Stop?" } })),
    ]});
    let task = create_task(&f, format!("Small change. {}", script(&lead))).await;
    start(&f, task).await;
    let (o, _) = wait_org(&f, task, "the escalation", |o, _| o.question.is_some()).await;
    let code = o.tasks.iter().find(|t| t.key == "code").unwrap();
    assert_eq!(code.state, "accepted");
    let accepted =
        o.context.iter().find(|c| c.text.contains("without a supervision turn")).expect("Core's acceptance");
    assert_eq!(accepted.source, "core");
    assert!(accepted.text.contains("recorded 1 commands with none failed"), "{}", accepted.text);
    // The lead's second turn was told the scope is finished, not asked to review the report.
    let prompts = supervision_prompts(task);
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1].contains("Every task in your scope is accepted or cancelled"), "{}", prompts[1]);
    assert!(!prompts[1].contains("Task code: "), "no review item for the accepted task");
}

#[tokio::test]
async fn limits_reject_a_directive_and_the_supervisor_sees_why() {
    let f = fixture().await;
    f.client
        .call::<OrganizationsSetSettings>(OrganizationsSetSettingsParams {
            project_id: f.project_id,
            limits: Some(json!({ "max_agents": 1 })),
            estimates: None,
            overrides: None,
        })
        .await
        .unwrap();
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "Two specialists", "agents": [
            { "key": "a", "title": "A", "kind": "specialist", "responsibility": "r", "scope": ["src"] }],
            "tasks": [{ "key": "t", "title": "T", "work": "implementation", "owner": "a" }] })),
        directive(json!({ "summary": "Still too many", "agents": [
            { "key": "b", "title": "B", "kind": "specialist", "responsibility": "r", "scope": ["src"] }] })),
        directive(json!({ "summary": "Need more people", "escalate": { "to": "user", "question": "May I add a specialist?" } })),
        directive(json!({ "summary": "Nothing is needed after all.", "done": true })),
    ]});
    let task = create_task(&f, format!("Small change. {}", script(&lead))).await;
    start(&f, task).await;
    let (o, _) = wait_org(&f, task, "the escalation", |o, _| o.question.is_some()).await;
    assert!(o.question.unwrap().contains("May I add a specialist?"));
    assert_eq!(o.agents.len(), 1, "nothing beyond the limit was created");
    let rejected = events(&f, "organization.directive_rejected").await;
    assert_eq!(rejected.len(), 2);
    assert!(rejected[0]["payload"]["error"].as_str().unwrap().contains("its limit"));
    // The answer goes back to the lead; with review required, "done" without a review is refused,
    // and after the repairs the organization waits for the user.
    f.client
        .call::<OrganizationsAnswer>(OrganizationsAnswerParams {
            task_id: task,
            text: "No, keep it small.".into(),
        })
        .await
        .unwrap();
    let (o, _) = wait_org(&f, task, "a wait after the refused done", |o, _| {
        o.status == "waiting" && o.question.is_none()
    })
    .await;
    assert!(o.reason.unwrap().contains("rejected"), "the refused done is explained");
    let rejected = events(&f, "organization.directive_rejected").await;
    assert!(rejected.iter().any(|e| e["payload"]["error"].as_str().unwrap().contains("independent review")));
}

#[tokio::test]
async fn settings_report_verified_capabilities_and_no_invented_skills() {
    let f = fixture().await;
    let s =
        f.client.call::<OrganizationsSettings>(ProjectIdParams { project_id: f.project_id }).await.unwrap();
    assert!(!s.profiles.is_empty());
    for p in &s.profiles {
        assert!(p.summary.contains("permission_routing"), "{}", p.summary);
        assert!(p.summary.contains("none configured"), "no skill estimates are invented: {}", p.summary);
    }
    assert!(
        f.client
            .call::<OrganizationsSetSettings>(OrganizationsSetSettingsParams {
                project_id: f.project_id,
                limits: Some(json!({ "max_concurrent_sessions": 2 })),
                estimates: None,
                overrides: None,
            })
            .await
            .is_err(),
        "the runtime cannot run two sessions in one workspace"
    );
    let s = f
        .client
        .call::<OrganizationsSetSettings>(OrganizationsSetSettingsParams {
            project_id: f.project_id,
            limits: None,
            estimates: Some(json!([{ "provider": "codex", "skills": { "coding": "strong" } }])),
            overrides: None,
        })
        .await
        .unwrap();
    assert!(s.profiles.iter().any(|p| p.provider == "codex" && p.summary.contains("coding strong")));
}

async fn no_review_required(f: &Fixture) {
    f.client
        .call::<switchyard_protocol::methods::IntegrationsSetSettings>(
            switchyard_protocol::methods::IntegrationsSetSettingsParams {
                project_id: f.project_id,
                require_review: false,
            },
        )
        .await
        .unwrap();
}

/// Core stops while a specialist works: after the restart the organization
/// waits (nothing restarts by itself), replays change nothing, and resuming
/// runs the interrupted work again.
#[tokio::test]
async fn a_restart_interrupts_the_running_turn_and_waits() {
    let mut f = fixture().await;
    no_review_required(&f).await;
    // lib/ has no allow rule: the write waits for an approval across the restart.
    let worker = json!({ "implement": [
        { "tool": "write:lib/a.txt", "report": implementation("first", &["lib/a.txt"]) },
        { "report": implementation("after the restart", &[]) } ]});
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One specialist", "agents": [
            { "key": "impl", "title": "Implementer", "kind": "specialist", "responsibility": "r", "scope": ["lib"], "provider": "claude_code" }],
            "tasks": [{ "key": "code", "title": "Code", "work": "implementation", "owner": "impl",
                "description": format!("Do it. {}", script(&worker)) }] })),
        directive(json!({ "summary": "ok", "assessments": [{ "task": "code", "verdict": "accept" }] })),
        directive(json!({ "summary": "Finished. Outstanding: none.", "done": true })),
    ]});
    let task = create_task(&f, format!("Restartable. {}", script(&lead))).await;
    start(&f, task).await;
    wait_org(&f, task, "the work turn", |o, _| o.activity.kind == "working").await;
    // Restart while the specialist waits for the approval of its write.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while events(&f, "agent.permission_requested").await.is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "the write never asked");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    f.core.restart().await;
    let (client, _rx) = f.core.connect().await;
    f.client = client;
    let (o, _) = wait_org(&f, task, "a wait after the restart", |o, _| o.status == "waiting").await;
    assert!(o.reason.clone().unwrap().contains("Core restarted"));
    let code = o.tasks.iter().find(|t| t.key == "code").unwrap().task_id.unwrap();
    assert_eq!(detail(&f, code).await.assignments.len(), 1, "nothing restarted automatically");
    // ADR 0053: the turn the restart ended is one turn, with its usage.
    let before = breakdown(&o);
    assert_eq!(member(&before, "impl").totals.turns, 1, "{before:?}");
    f.core.restart().await;
    let (client, _rx) = f.core.connect().await;
    f.client = client;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let o = org(&f, task).await;
    assert_eq!(o.status, "waiting");
    assert_eq!(detail(&f, code).await.assignments.len(), 1, "a replay creates nothing");
    assert_eq!(breakdown(&o), before, "a restart neither loses nor repeats usage");
    assert_eq!(o.usage.tokens, journal_sum(&f).await.0);
    f.client
        .call::<switchyard_protocol::methods::WorkflowsResume>(TaskIdParams { task_id: task })
        .await
        .unwrap();
    let (o, _) = wait_org(&f, task, "delivery", |o, _| o.status == "done").await;
    assert_eq!(detail(&f, code).await.assignments.len(), 2);
    let after = breakdown(&o);
    assert_eq!(member(&after, "impl").totals.turns, 2, "{after:?}");
    let (tokens, _, completed) = journal_sum(&f).await;
    assert_eq!((after.total.total_tokens, after.total.turns), (tokens, completed));
}

#[tokio::test]
async fn pause_and_cancel_go_through_the_workflow() {
    let f = fixture().await;
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "Escalate", "escalate": { "to": "user", "question": "Which language?" } })) ]});
    let task = create_task(&f, format!("Cancel me. {}", script(&lead))).await;
    start(&f, task).await;
    wait_org(&f, task, "the question", |o, _| o.question.is_some()).await;
    let w = f
        .client
        .call::<switchyard_protocol::methods::WorkflowsCancel>(
            switchyard_protocol::methods::WorkflowsCancelParams {
                task_id: task,
                reason: Some("not needed".into()),
            },
        )
        .await
        .unwrap()
        .workflow;
    assert_eq!((w.definition.as_str(), w.status.as_str()), ("organization", "cancelled"));
    let o = org(&f, task).await;
    assert_eq!(o.status, "cancelled");
    assert_eq!(
        detail(&f, task).await.task.status,
        TaskStatus::Cancelled,
        "stopping the team cancels the task"
    );
}

/// Stopping a team cancels the objective and its open subtasks; starting it
/// again with its work continues in the same workspace with a new team.
#[tokio::test]
async fn a_stopped_team_closes_its_tasks_and_starts_again_with_its_work() {
    let f = fixture().await;
    // lib/ has no allow rule: the worker waits on an approval while the team is stopped.
    let worker = json!({ "implement": [{ "tool": "write:lib/a.txt", "report": implementation("first", &["lib/a.txt"]) }] });
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One specialist", "agents": [
            { "key": "impl", "title": "Implementer", "kind": "specialist", "responsibility": "r", "scope": ["lib"], "provider": "claude_code" }],
            "tasks": [{ "key": "code", "title": "Code", "work": "implementation", "owner": "impl",
                "description": format!("Do it. {}", script(&worker)) }] })) ]});
    let task = create_task(&f, format!("Stop me. {}", script(&lead))).await;
    start(&f, task).await;
    let (o, _) = wait_org(&f, task, "the work turn", |o, _| o.activity.kind == "working").await;
    let code = o.tasks.iter().find(|t| t.key == "code").unwrap().task_id.unwrap();
    f.client
        .call::<switchyard_protocol::methods::WorkflowsCancel>(
            switchyard_protocol::methods::WorkflowsCancelParams {
                task_id: task,
                reason: Some("start over".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(detail(&f, task).await.task.status, TaskStatus::Cancelled);
    assert_eq!(detail(&f, code).await.task.status, TaskStatus::Cancelled, "the open subtask is closed too");
    let again = f
        .client
        .call::<switchyard_protocol::methods::TasksStartAgain>(
            switchyard_protocol::methods::TasksStartAgainParams {
                task_id: task,
                keep_work: true,
                definition: None,
                lead: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(again.start_error, None);
    let w = again.workflow.unwrap();
    assert_eq!(w.definition, "organization", "a team starts a team again");
    assert_eq!(w.workspace_id, Some(o.workspace_id));
    assert_eq!(w.continues_task_id, Some(task));
    wait_org(&f, again.task.id, "the new team", |o, _| o.status != "pending").await;
}

/// ADR 0046: after accepted work an independent referee (not the lead's
/// provider) checks the objective; a "drifting" verdict stops a running team
/// for the user with the referee's reasons, and the report is on the team.
#[tokio::test]
async fn a_goal_check_after_accepted_work_stops_a_drifting_team() {
    let f = fixture_with(|c| c.watchdog_interval = Duration::from_millis(100)).await;
    let worker = json!({ "implement": [{ "tool": "write:src/greet.txt", "report": implementation("Greeting", &["src/greet.txt"]) }] });
    let verdict = json!({ "verdict": "drifting", "summary": "The greeting is done; the extra work is not part of it.",
        "criteria": [{ "criterion": "src/greet.txt greets", "status": "met", "evidence": "src/greet.txt" }],
        "off_goal": ["code"] });
    let lead = json!({
        "supervise": [
            directive(json!({ "summary": "One specialist", "agents": [
                { "key": "impl", "title": "Implementer", "kind": "specialist", "responsibility": "r", "scope": ["src"], "provider": "claude_code" }],
                "tasks": [{ "key": "code", "title": "Code", "work": "implementation", "owner": "impl",
                    "description": format!("Do it. {}", script(&worker)) }] })),
            directive(json!({ "summary": "ok", "assessments": [{ "task": "code", "verdict": "accept" }] })),
            // The next supervision turn waits on an approval: the team is running when the check lands.
            { "tool": "cmd:echo hold", "text": "```switchyard-org\n{\"summary\": \"Finished. Outstanding: none.\", \"done\": true}\n```" },
        ],
        "goal": { "text": format!("The work is checked.\n\n```switchyard-goal\n{verdict}\n```") },
    });
    let task = create_task(&f, format!("Greet. {}", script(&lead))).await;
    start(&f, task).await;
    let (o, _) =
        wait_org(&f, task, "the drifting verdict", |o, _| o.goal.is_some() && o.status == "waiting").await;
    // The goal keeper is reported with the team: who checks, not checking now, no failure.
    let keeper = o.goal_keeper.clone().unwrap();
    assert!(keeper.referee.is_some() && !keeper.checking && keeper.last_error.is_none(), "{keeper:?}");
    let goal = o.goal.unwrap();
    assert_eq!(goal["verdict"], "drifting");
    assert_eq!(goal["criteria"][0]["status"], "met");
    assert!(
        !goal["by"].as_str().unwrap().starts_with("Codex"),
        "the referee is not the lead's provider: {goal}"
    );
    let reason = o.reason.unwrap();
    assert!(
        reason.contains("drifting from the objective") && reason.contains("\u{201c}Code\u{201d}"),
        "{reason}"
    );
    let checked = events(&f, "organization.goal_checked").await;
    assert_eq!(checked.len(), 1, "{checked:?}");
    assert_eq!(checked[0]["payload"]["verdict"], "drifting");
    assert!(o.context.iter().any(|c| c.text.starts_with("Goal check (drifting)")));
}

/// A specialist's turn fails without a report (a usage limit, say): the step
/// ends as failed instead of waiting for a follow-up nobody sends; the team
/// retries it once, then its supervisor decides (here: asks the user).
#[tokio::test]
async fn a_failed_turn_ends_the_step_and_reaches_the_supervisor() {
    let f = fixture().await;
    no_review_required(&f).await;
    let worker =
        json!({ "implement": [{ "fail": "usage limit reached" }, { "fail": "usage limit reached" }] });
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One specialist", "agents": [
            { "key": "impl", "title": "Implementer", "kind": "specialist", "responsibility": "r", "scope": ["lib"], "provider": "claude_code" }],
            "tasks": [{ "key": "code", "title": "Code", "work": "implementation", "owner": "impl",
                "description": format!("Do it. {}", script(&worker)) }] })),
        directive(json!({ "summary": "The implementer cannot work.",
            "escalate": { "to": "user", "question": "The implementer's agent fails every turn: switch its provider?" } })),
    ]});
    let task = create_task(&f, format!("Failing worker. {}", script(&lead))).await;
    start(&f, task).await;
    let (o, _) = wait_org(&f, task, "the lead's question after the failures", |o, _| {
        o.status == "waiting" && o.question.is_some()
    })
    .await;
    assert!(o.question.unwrap().contains("fails every turn"));
    let ended = events(&f, "task.assignment_ended").await;
    let failed: Vec<_> = ended
        .iter()
        .filter(|e| e["payload"]["outcome"].as_str().is_some_and(|s| s.contains("the turn failed")))
        .collect();
    assert_eq!(failed.len(), 2, "one try and one retry, each ended as failed: {ended:?}");
    assert!(failed.iter().all(|e| e["payload"]["status"] == "failed"));
    // ADR 0052: the member failed before it could report, and both views say so.
    let (o, _) = wait_org(&f, task, "the org view", |_, _| true).await;
    let code = o.tasks.iter().find(|t| t.key == "code").unwrap();
    assert_eq!(code.report_state, "failed_before_report", "{code:?}");
    let prompts = supervision_prompts(task);
    let p = prompts.last().unwrap();
    assert!(p.contains("last turn: failed before reporting"), "{p}");
    assert!(p.contains("code (impl, failed before reporting)"), "{p}");
}

/// ADR 0049: a specialist whose provider reports a usage limit with its reset
/// time is not retried into the limit and its work does not bounce to a lead
/// on the same provider: the team waits for the reset and then continues by
/// itself, and the task is done.
#[tokio::test]
async fn a_usage_limit_holds_the_team_until_the_reset_then_it_continues() {
    let f = fixture_with(|c| c.watchdog_interval = Duration::from_millis(100)).await;
    no_review_required(&f).await;
    let worker = json!({ "implement": [
        { "api_error": { "error": "rate_limit", "status": 429, "text": "You've hit your limit", "resets_in_ms": 1500 } },
        { "tool": "write:src/greet.txt", "report": implementation("Greeting", &["src/greet.txt"]) },
    ]});
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One specialist", "agents": [
            { "key": "impl", "title": "Implementer", "kind": "specialist", "responsibility": "r", "scope": ["src"], "provider": "claude_code" }],
            "tasks": [{ "key": "code", "title": "Code", "work": "implementation", "owner": "impl",
                "description": format!("Do it. {}", script(&worker)) }] })),
        directive(json!({ "summary": "ok", "assessments": [{ "task": "code", "verdict": "accept" }] })),
    ]});
    let task = create_task(&f, format!("Limited worker. {}", script(&lead))).await;
    start(&f, task).await;
    let (o, d) = wait_org(&f, task, "the wait for the reset", |o, _| {
        o.status == "waiting" && o.reason.as_deref().is_some_and(|r| r.contains("continues by itself"))
    })
    .await;
    assert!(o.reason.clone().unwrap().contains("reached its usage limit"), "{:?}", o.reason);
    assert!(d.workflow.as_ref().unwrap().retry_at_ms.is_some(), "the UI sees when it continues");
    // The team continues by itself after the reset; the work is accepted.
    wait_org(&f, task, "the accepted work", |o, _| {
        o.tasks.iter().any(|t| t.key == "code" && t.state == "accepted")
    })
    .await;
    let ended = events(&f, "task.assignment_ended").await;
    let failed = ended
        .iter()
        .filter(|e| e["payload"]["outcome"].as_str().is_some_and(|s| s.contains("the turn failed")))
        .count();
    assert_eq!(failed, 1, "no retry into the limit: {ended:?}");
}

/// A lead whose directives keep being refused (one agent allowed, it plans
/// two): the team stops for the user after the repairs.
fn refused_lead(diagnosis: &Value, then: Vec<Value>) -> Value {
    let too_many = || {
        directive(json!({ "summary": "Two specialists", "agents": [
            { "key": "a", "title": "A", "kind": "specialist", "responsibility": "r", "scope": ["src"] },
            { "key": "b", "title": "B", "kind": "specialist", "responsibility": "r", "scope": ["src"] }] }))
    };
    let mut supervise = vec![too_many(), too_many(), too_many(), too_many()];
    supervise.extend(then);
    json!({
        "supervise": supervise,
        "diagnose": { "text": format!("I read the journal.\n\n```switchyard-diagnosis\n{diagnosis}\n```") },
    })
}

async fn one_agent_allowed(f: &Fixture) {
    f.client
        .call::<OrganizationsSetSettings>(OrganizationsSetSettingsParams {
            project_id: f.project_id,
            limits: Some(json!({ "max_agents": 1 })),
            estimates: None,
            overrides: None,
        })
        .await
        .unwrap();
}

async fn diagnosis(f: &Fixture, task: Uuid) -> switchyard_protocol::methods::DiagnosisResult {
    f.client.call::<switchyard_protocol::methods::DiagnosisGet>(TaskIdParams { task_id: task }).await.unwrap()
}

/// ADR 0050: a team that stops for the user is diagnosed by an independent
/// agent from Core's records; a `message_lead` remedy reaches the lead by
/// itself (as a claim, not verified context) and the team continues.
#[tokio::test]
async fn a_stopped_team_is_diagnosed_and_the_lead_gets_the_advice() {
    let f = fixture_with(|c| {
        c.watchdog_interval = Duration::from_millis(100);
        c.watchdog_limits.diagnose_after_ms = 0;
    })
    .await;
    one_agent_allowed(&f).await;
    no_review_required(&f).await;
    let d = json!({ "cause": "agent", "summary": "The lead plans two specialists where one is allowed.",
        "evidence": ["organization.directive_rejected: its limit"], "remedy": "message_lead",
        "message": "Plan with one specialist, or finish." });
    let lead = refused_lead(&d, vec![directive(json!({ "summary": "Nothing is needed.", "done": true }))]);
    let task = create_task(&f, format!("Small change. {}", script(&lead))).await;
    start(&f, task).await;
    let (o, _) = wait_org(&f, task, "the advice reached the lead", |o, _| {
        o.context.iter().any(|c| c.source == "diagnostician")
    })
    .await;
    let advice = o.context.iter().find(|c| c.source == "diagnostician").unwrap();
    assert_eq!(advice.status, "claim", "a diagnosis is never verified context");
    assert!(advice.text.contains("Plan with one specialist"), "{}", advice.text);
    let diagnosed = events(&f, "task.diagnosed").await;
    assert_eq!(diagnosed.len(), 1, "one diagnosis per wait: {diagnosed:?}");
    let p = &diagnosed[0]["payload"];
    assert_eq!(p["diagnosis"]["remedy"], "message_lead");
    assert_eq!(p["applied"], "Handed the diagnosis to the lead.");
    assert!(!p["by"].as_str().unwrap().is_empty());
    // The lead continued with the advice: a fifth supervision turn ran.
    wait_org(&f, task, "the lead's next turn", |o, _| o.usage.supervision_turns >= 5).await;
}

/// A suspected Switchyard bug: nothing is done by itself; the diagnosis,
/// with its bug report, is shown for the current wait and only once.
#[tokio::test]
async fn a_suspected_switchyard_bug_is_reported_to_the_user_not_worked_around() {
    let f = fixture_with(|c| {
        c.watchdog_interval = Duration::from_millis(100);
        c.watchdog_limits.diagnose_after_ms = 0;
    })
    .await;
    one_agent_allowed(&f).await;
    let d = json!({ "cause": "switchyard", "summary": "The limit refuses a reasonable plan.",
        "evidence": ["directive_rejected x4"], "remedy": "ask_user",
        "message": "Raise the agent limit in the project's team settings, then Resume.",
        "bug": { "title": "One-agent limit refuses every plan", "observed": "o", "expected": "e", "reproduce": "r" } });
    let task = create_task(&f, format!("Small change. {}", script(&refused_lead(&d, vec![])))).await;
    start(&f, task).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let r = loop {
        let r = diagnosis(&f, task).await;
        if r.diagnosis.is_some() {
            break r;
        }
        assert!(tokio::time::Instant::now() < deadline, "no diagnosis: {r:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let got = r.diagnosis.unwrap();
    assert_eq!((got.cause.as_str(), got.remedy.as_str()), ("switchyard", "ask_user"));
    assert_eq!(got.bug.unwrap().title, "One-agent limit refuses every plan");
    assert_eq!(got.applied, None, "nothing automatic for the user's decision");
    assert_eq!(org(&f, task).await.status, "waiting");
    // Not diagnosed again while the same wait lasts.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(events(&f, "task.diagnosed").await.len(), 1);
}

fn workspace_of(f: &Fixture, o: &OrganizationInfo) -> std::path::PathBuf {
    f.core
        .dir
        .path()
        .join("data")
        .join("workspaces")
        .join(f.project_id.to_string())
        .join(o.workspace_id.to_string())
}

/// The lead's whole supervision prompts so far, oldest first, as the fake
/// received them (the journal keeps only a prompt's start).
fn supervision_prompts(task: Uuid) -> Vec<String> {
    let dir = std::env::temp_dir().join("switchyard-fake-report");
    (0..)
        .map_while(|n| std::fs::read_to_string(dir.join(format!("{task}-supervise-{n}.prompt"))).ok())
        .collect()
}

/// ADR 0052 acceptance: a member investigates without changing a file and
/// reports several findings with their evidence, the tests it ran, open
/// questions and a blocker. The lead's next prompt carries all of it next to
/// Switchyard's own record (the commands it saw, their exit codes, Git), and
/// the complete report is a file the read-only lead can open: no database or
/// log reading. The fake lead's decision is scripted; what this proves is
/// that the information reaches it.
#[tokio::test]
async fn the_lead_receives_a_members_complete_investigation_report() {
    let mut f = fixture().await;
    no_review_required(&f).await;
    // Shell commands run without asking (an allow rule per command would do too).
    f.client
        .call::<PoliciesSetAutoMode>(PoliciesSetAutoModeParams {
            project_id: f.project_id,
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    // ADR 0058: an investigation's test run needs the operator's explicit
    // authorization even in auto mode; here an exact-command rule gives it.
    f.client
        .call::<PoliciesCreate>(PoliciesCreateParams {
            project_id: f.project_id,
            workspace_id: None,
            category: OperationCategory::Shell,
            decision: PolicyDecision::Allow,
            conditions: PolicyConditions { path_prefix: None, command: Some("cargo test -p parse".into()) },
            description: "the operator allows this investigation's test run".into(),
            enabled: None,
        })
        .await
        .unwrap();
    let report = json!({
        "type": "findings",
        "summary": "The parser has three problems; one claimed test failed.",
        "findings": [
            { "severity": "high", "title": "Panics on empty input", "path": "src/parse.rs", "line": 40,
              "evidence": "src/parse.rs:40 calls unwrap() on the first token",
              "explanation": "An empty file reaches the unwrap.", "suggestion": "Return ParseError::Empty" },
            { "severity": "medium", "title": "Quadratic scan", "path": "src/scan.rs",
              "evidence": "nested loops over the whole input at src/scan.rs:12-30" },
            { "severity": "low", "title": "Comment names the wrong encoding", "path": "src/lib.rs", "line": 3,
              "evidence": "the comment says UTF-16; read_to_string reads UTF-8" }
        ],
        "tests_run": [
            { "command": "cargo test -p parse", "outcome": "passed" },
            { "command": "fail 1", "outcome": "passed", "note": "the scan suite" },
            { "command": "cargo bench", "outcome": "skipped", "note": "too slow in the workspace" }
        ],
        "open_questions": ["Should empty input be an error or an empty document?"],
        "blockers": ["No access to the production corpus to measure the scan"]
    });
    let analyst = json!({ "investigate": [
        { "tools": ["cmd:cargo test -p parse", "cmd:fail 1"], "report": report },
    ]});
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One analyst investigates; nothing changes.",
            "agents": [{ "key": "analyst", "title": "Parser analyst", "kind": "specialist",
                "responsibility": "Investigate the parser", "scope": ["src"], "capabilities": ["analysis"], "provider": "codex" }],
            "tasks": [{ "key": "audit", "title": "Audit the parser", "work": "investigation", "owner": "analyst", "scope": ["src"],
                "description": format!("Find the parser's problems; change nothing. {}", script(&analyst)),
                "acceptance": ["Each problem has evidence"] }] })),
        directive(json!({ "summary": "The analyst's scan test claim is contradicted by Switchyard's record.",
            "escalate": { "to": "user", "question": "Empty input: an error or an empty document?" } })),
        directive(json!({ "summary": "Empty input is an error; the audit needs a rerun of the scan tests.",
            "escalate": { "to": "user", "question": "Rerun the scan tests with the corpus?" } })),
    ]});
    let task = create_task(&f, format!("Audit the parser. {}", script(&lead))).await;
    start(&f, task).await;
    let (o, _) =
        wait_org(&f, task, "the lead's question after the report", |o, _| o.question.is_some()).await;

    // organizations.get: the member's work is reported; no file changed.
    let org_events: Vec<String> =
        events(&f, "organization.").await.iter().map(|e| e.to_string().chars().take(400).collect()).collect();
    let audit = o.tasks.iter().find(|t| t.key == "audit").unwrap_or_else(|| panic!("{org_events:#?}"));
    assert_eq!(audit.report_state, "reported");
    let workspace = workspace_of(&f, &o);

    // The lead's prompt after the report: findings with paths and evidence,
    // claimed tests checked against the ledger, questions, blockers, Git.
    let prompts = supervision_prompts(task);
    assert_eq!(prompts.len(), 2, "plan, then the report");
    let p = &prompts[1];
    for needle in [
        "last turn: reported",
        "Summary (findings report, a claim): The parser has three problems",
        "Finding 1 of 3 [high] at src/parse.rs:40: Panics on empty input",
        "evidence: src/parse.rs:40 calls unwrap() on the first token",
        "suggestion: Return ParseError::Empty",
        "Finding 2 of 3 [medium] at src/scan.rs: Quadratic scan",
        "Finding 3 of 3 [low] at src/lib.rs:3",
        "`cargo test -p parse` claimed passed; confirmed by Switchyard (exit code 0)",
        "`fail 1` claimed passed; CONTRADICTED by Switchyard (exit code 1)",
        "`cargo bench` claimed skipped; Switchyard saw no such command",
        "Open questions:",
        "Should empty input be an error or an empty document?",
        "Blockers:",
        "No access to the production corpus",
        "no file in the workspace differs (Git)",
        "commands run in this work: 2, of which 1 failed",
        "Full report: `.switchyard/report-audit.md`",
        "- audit (analyst, reported): `.switchyard/report-audit.md`",
        // The failed command's own output, from Switchyard's record (Codex: combined output).
        "Output of failed commands",
        "`fail 1` failed, exit code 1 — output:\n      fake failure",
    ] {
        assert!(p.contains(needle), "the lead's prompt lacks {needle:?}:\n{p}");
    }
    assert!(
        !p.contains("UNSTRUCTURED MEMBER CLAIM"),
        "a complete report needs no fallback in the prompt:\n{p}"
    );
    assert!(!p.contains("ok\n"), "no output of successful commands:\n{p}");
    // The complete report, readable by the read-only lead in the workspace (Git ignores it).
    let file = std::fs::read_to_string(workspace.join(".switchyard/report-audit.md")).unwrap();
    for needle in [
        "# Task audit (analyst): reported",
        "evidence: nested loops over the whole input at src/scan.rs:12-30",
        "explanation: An empty file reaches the unwrap.",
        "(note: the scan suite)",
        "cargo test -p parse` succeeded, exit code 0",
        "`fail 1` failed, exit code 1",
        // The rest of the final message is kept, labelled as a claim.
        "SUPPLEMENTARY UNSTRUCTURED MEMBER CLAIM",
        "> Work summary.",
    ] {
        assert!(file.contains(needle), "the report file lacks {needle:?}:\n{file}");
    }
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(&workspace)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&status.stdout), "", "nothing changed and nothing to commit");

    // After a restart the report is rebuilt from Core's records, not from memory:
    // the next supervision turn (the user's answer) points to it again, rewritten.
    std::fs::write(workspace.join(".switchyard/report-audit.md"), "tampered").unwrap();
    f.core.restart().await;
    let (client, _rx) = f.core.connect().await;
    f.client = client;
    f.client
        .call::<OrganizationsAnswer>(OrganizationsAnswerParams { task_id: task, text: "An error.".into() })
        .await
        .unwrap();
    wait_org(&f, task, "the lead's next question", |o, _| {
        o.question.as_deref().is_some_and(|q| q.contains("Rerun the scan tests"))
    })
    .await;
    let prompts = supervision_prompts(task);
    assert_eq!(prompts.len(), 3);
    assert!(
        prompts[2].contains("- audit (analyst, reported): `.switchyard/report-audit.md`"),
        "{}",
        prompts[2]
    );
    let file = std::fs::read_to_string(workspace.join(".switchyard/report-audit.md")).unwrap();
    assert!(
        file.contains("Finding 3 of 3") && file.contains("CONTRADICTED"),
        "rewritten after the restart: {file}"
    );
}

/// ADR 0052: a final message whose report Switchyard cannot use is not "no
/// report": the lead and `organizations.get` see it as unusable.
#[tokio::test]
async fn an_unusable_report_is_shown_as_unusable() {
    let f = fixture().await;
    no_review_required(&f).await;
    let unusable =
        json!({ "text": "Done.\n\n```switchyard-report\n{\"type\": \"findings\", \"summary\": \n```" });
    // The turn and its automatic retry.
    let worker = json!({ "investigate": [unusable.clone(), unusable] });
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One analyst", "agents": [
            { "key": "analyst", "title": "Analyst", "kind": "specialist", "responsibility": "r", "scope": ["src"], "provider": "claude_code" }],
            "tasks": [{ "key": "look", "title": "Look", "work": "investigation", "owner": "analyst", "scope": ["src"],
                "description": format!("Look. {}", script(&worker)) }] })),
        directive(json!({ "summary": "The report could not be used.",
            "escalate": { "to": "user", "question": "The analyst's report is unusable: retry?" } })),
    ]});
    let task = create_task(&f, format!("Unusable report. {}", script(&lead))).await;
    start(&f, task).await;
    let (o, _) = wait_org(&f, task, "the lead's question", |o, _| o.question.is_some()).await;
    let look = o.tasks.iter().find(|t| t.key == "look").unwrap();
    assert_eq!(look.report_state, "unusable", "{look:?}");
    let prompts = supervision_prompts(task);
    let p = prompts.last().unwrap();
    assert!(p.contains("last turn: unusable report block"), "{p}");
    assert!(p.contains("- look (analyst, unusable report block): `.switchyard/report-look.md`"), "{p}");
    assert!(p.contains("its report block could not be used, so nothing below is structured"), "{p}");
    let file = std::fs::read_to_string(workspace_of(&f, &o).join(".switchyard/report-look.md")).unwrap();
    assert!(
        file.contains("unusable report block")
            && file.contains("The member's report block could not be used"),
        "{file}"
    );
}

/// A secret-shaped value the redaction rules know (ADR 0051).
const LEAKED: &str = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWx";

/// A one-analyst team whose analyst plays `analyst`, its lead then asking the
/// user; returns the task, the organization and the lead's prompt after the
/// analyst's turn.
async fn one_analyst(f: &Fixture, analyst: serde_json::Value) -> (Uuid, OrganizationInfo, String) {
    one_analyst_on(f, "codex", analyst).await
}

async fn one_analyst_on(
    f: &Fixture,
    provider: &str,
    analyst: serde_json::Value,
) -> (Uuid, OrganizationInfo, String) {
    no_review_required(f).await;
    f.client
        .call::<PoliciesSetAutoMode>(PoliciesSetAutoModeParams {
            project_id: f.project_id,
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One analyst", "agents": [
            { "key": "analyst", "title": "Analyst", "kind": "specialist", "responsibility": "r", "scope": ["src"], "provider": provider }],
            "tasks": [{ "key": "audit", "title": "Audit", "work": "investigation", "owner": "analyst", "scope": ["src"],
                "description": format!("Audit; change nothing. {}", script(&analyst)) }] })),
        directive(json!({ "summary": "Assessed.", "escalate": { "to": "user", "question": "Next?" } })),
    ]});
    let task = create_task(f, format!("Audit. {}", script(&lead))).await;
    start(f, task).await;
    let (o, _) = wait_org(f, task, "the lead's question", |o, _| o.question.is_some()).await;
    let prompts = supervision_prompts(task);
    let p = prompts.last().cloned().unwrap();
    (task, o, p)
}

/// ADR 0052 addendum: a member that ends without a report block is "no
/// report", not "unusable"; its final message reaches the lead labelled as an
/// unstructured claim, with the end of its failed commands' output, redacted
/// and bounded.
#[tokio::test]
async fn a_missing_report_reaches_the_lead_as_an_unstructured_claim_with_failed_output() {
    let f = fixture().await;
    let prose = format!(
        "I audited the parser.\n1. src/parse.rs:40 unwraps the first token, so empty input panics.\n\
         2. src/scan.rs is quadratic.\nOpen question: should empty input be an error?\n\
         Blocker: the corpus is missing. The key I saw was {LEAKED}."
    );
    let turn = json!({ "tools": [format!("cmd:failout 3 400 FAILED test_order: expected [a, b] with key {LEAKED}")],
        "text": prose });
    // The turn and its automatic retry.
    let (_, o, p) = one_analyst(&f, json!({ "investigate": [turn.clone(), turn] })).await;
    let audit = o.tasks.iter().find(|t| t.key == "audit").unwrap();
    assert_eq!(audit.report_state, "no_report", "{audit:?}");
    let file = std::fs::read_to_string(workspace_of(&f, &o).join(".switchyard/report-audit.md")).unwrap();
    for (what, text) in [("prompt", &p), ("file", &file)] {
        for needle in [
            "UNSTRUCTURED MEMBER CLAIM: the member's final message (it sent no structured report",
            "> 1. src/parse.rs:40 unwraps the first token, so empty input panics.",
            "> Blocker: the corpus is missing.",
            "Output of failed commands",
            "exit code 3 — output (end only):",
            "noise line 399",
            "FAILED test_order: expected [a, b] with key [redacted]",
        ] {
            assert!(text.contains(needle), "the {what} lacks {needle:?}:\n{text}");
        }
        assert!(
            !text.contains(LEAKED) && !text.contains("sk-ant-api03"),
            "the {what} leaks the secret:\n{text}"
        );
        assert!(!text.contains("unusable"), "a missing block is not an unusable report ({what}):\n{text}");
        assert!(!text.contains("noise line 0\n"), "only the end of the output ({what})");
        assert!(!text.contains("Finding 1 of"), "prose is never a finding ({what})");
    }
    assert!(p.contains("last turn: finished without a structured report"), "{p}");
    assert!(p.contains("The member finished without a structured report block."), "{p}");
    // The output is bounded per command.
    let start = p.find("exit code 3 — output (end only):").unwrap();
    let after = &p[start..];
    let end = after.find("FAILED test_order").unwrap();
    let kept: usize = after[..end].lines().skip(1).map(|l| l.trim_start().chars().count() + 1).sum();
    // At most `OUTPUT_TAIL` (1,200 characters) of the output, from its end.
    assert!(kept <= 1200, "{kept}");
}

/// ADR 0052 addendum: a report block with only a summary is incomplete; the
/// rest of the final message reaches the lead as a supplementary claim.
#[tokio::test]
async fn a_partial_report_brings_the_rest_of_the_final_message_to_the_lead() {
    let f = fixture().await;
    let text = "Findings:\n1. src/encoding.rs:2 says UTF-16 but opens UTF-8 (evidence: line 3).\n\
        2. tests fail on ordering.\n\n```switchyard-report\n{\"type\": \"findings\", \"summary\": \"Two problems.\"}\n```";
    let (_, o, p) = one_analyst(&f, json!({ "investigate": [{ "text": text }] })).await;
    let audit = o.tasks.iter().find(|t| t.key == "audit").unwrap();
    assert_eq!(audit.report_state, "incomplete", "{audit:?}");
    for needle in [
        "last turn: incomplete structured report",
        "Summary (findings report, a claim): Two problems.",
        "INCOMPLETE structured report: the report block has only a summary.",
        "SUPPLEMENTARY UNSTRUCTURED MEMBER CLAIM",
        "> 1. src/encoding.rs:2 says UTF-16 but opens UTF-8 (evidence: line 3).",
        "- audit (analyst, incomplete structured report): `.switchyard/report-audit.md`",
    ] {
        assert!(p.contains(needle), "the lead's prompt lacks {needle:?}:\n{p}");
    }
    assert!(!p.contains("Finding 1 of"), "prose is never a structured finding:\n{p}");
}

/// ADR 0036 addendum: the failed tool operations the observation counts, as
/// Switchyard journaled them for one organization.
async fn observations(f: &Fixture) -> Vec<String> {
    events(f, "organization.observed").await.iter().map(|e| e["payload"]["text"].to_string()).collect()
}

/// A step that keeps the turn open, as a real CLI is still working when Core
/// interrupts it: a Read with a field the policy does not know asks, and waits.
const HOLD: &str = r#"tool:Read|{"file_path": "$CWD/src/hold.py", "hold": true}"#;

/// A report that names what the commands showed.
fn audit_report() -> serde_json::Value {
    json!({ "type": "findings", "summary": "Two problems; the tests fail.",
        "findings": [{ "severity": "high", "title": "Wrong order", "path": "src/scan.py", "line": 3,
            "evidence": "the test fails with ['x','y'] != ['y','x']" }],
        "tests_run": [{ "command": "fail 1", "outcome": "failed" }],
        "open_questions": ["Is exit 3 intended?"], "blockers": ["corpus/ is missing"] })
}

/// ADR 0036 addendum: commands that ran and exited non-zero (a failing test,
/// a diagnostic that exits 3, a probe for a missing file) are evidence, not
/// failed tool operations: four of them do not interrupt an investigation, and
/// the report, with their exit codes and output, reaches the lead.
#[tokio::test]
async fn commands_that_exit_non_zero_do_not_consume_the_failure_allowance() {
    let f = fixture().await;
    let turn = json!({ "tools": [
        "cmd:fail 1",
        "cmd:failout 3 0 OK: 3 modules import cleanly",
        "cmd:failout 1 0 cat: corpus/index.txt: No such file or directory",
        "cmd:failout 2 0 rg: corpus: No such file or directory",
    ], "report": audit_report() });
    let (_, o, p) = one_analyst(&f, json!({ "investigate": [turn] })).await;
    assert!(observations(&f).await.is_empty(), "nothing interrupted the analyst");
    let audit = o.tasks.iter().find(|t| t.key == "audit").unwrap();
    assert_eq!(audit.report_state, "reported", "{audit:?}");
    for needle in [
        "Finding 1 of 1 [high] at src/scan.py:3: Wrong order",
        "`fail 1` claimed failed; confirmed by Switchyard (exit code 1)",
        "commands run in this work: 4, of which 4 failed",
        "exit code 3 — output:\n      OK: 3 modules import cleanly",
        "cat: corpus/index.txt: No such file or directory",
        "Blockers:\n  - corpus/ is missing",
    ] {
        assert!(p.contains(needle), "the lead's prompt lacks {needle:?}:\n{p}");
    }
}

/// The same with Claude, whose Bash reports a non-zero exit in its result text,
/// mixed with tool operations that genuinely failed: three non-zero exits and
/// two tool errors stay under the limit; a third tool error interrupts the turn.
#[tokio::test]
async fn only_genuine_tool_failures_count_in_a_mixed_sequence() {
    let missing = |n: u32| format!(r#"tool:Read|{{"file_path": "$CWD/src/missing{n}.py"}}"#);
    // The fake Claude's Bash: `tool:Bash|{"command": ...}`.
    let bash = |c: &str| format!("tool:Bash|{}", json!({ "command": c }));
    let tools = |genuine: u32| {
        let mut t = vec![
            bash("fail 1"),
            missing(1),
            bash("failout 3 0 OK"),
            missing(2),
            bash("failout 1 0 cat: corpus: No such file or directory"),
        ];
        if genuine == 3 {
            t.push(missing(3));
            t.push(HOLD.to_owned());
        }
        t
    };
    // Two genuine failures among five failed operations: the turn reports.
    let f = fixture().await;
    let turn = json!({ "tools": tools(2), "report": audit_report() });
    let (_, o, p) = one_analyst_on(&f, "claude_code", json!({ "investigate": [turn] })).await;
    assert!(observations(&f).await.is_empty(), "two tool errors are under the limit");
    assert_eq!(o.tasks.iter().find(|t| t.key == "audit").unwrap().report_state, "reported");
    assert!(p.contains("`fail 1` claimed failed; confirmed by Switchyard (exit code 1)"), "{p}");

    // A third genuine failure interrupts it, after the three non-zero exits.
    let f = fixture().await;
    let turn = json!({ "tools": tools(3), "report": audit_report() });
    let (_, o, p) = one_analyst_on(&f, "claude_code", json!({ "investigate": [turn] })).await;
    let seen = observations(&f).await;
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(seen[0].contains("had 3 failed tool operations in one turn"), "{seen:?}");
    assert_eq!(o.tasks.iter().find(|t| t.key == "audit").unwrap().report_state, "interrupted");
    // Six failed, and the held one never finished.
    assert!(p.contains("commands run in this work: 7, of which 6 failed"), "{p}");
}

/// The protection itself is unchanged: three tool operations that failed
/// without running a command interrupt the turn at once.
#[tokio::test]
async fn three_genuine_tool_failures_still_interrupt_the_turn() {
    let f = fixture().await;
    let mut tools: Vec<String> =
        (1..=3).map(|n| format!(r#"tool:Read|{{"file_path": "$CWD/src/m{n}.py"}}"#)).collect();
    tools.push(HOLD.to_owned());
    let turn = json!({ "tools": tools, "report": audit_report() });
    let (_, o, p) = one_analyst_on(&f, "claude_code", json!({ "investigate": [turn] })).await;
    let seen = observations(&f).await;
    assert!(seen.len() == 1 && seen[0].contains("had 3 failed tool operations in one turn"), "{seen:?}");
    assert_eq!(o.tasks.iter().find(|t| t.key == "audit").unwrap().report_state, "interrupted");
    assert!(p.contains("last turn: interrupted"), "{p}");
    // ADR 0053: the interrupted turn reported no counts: it is counted as a
    // turn without tokens, and the lead's figure says it is a lower bound.
    let b = breakdown(&o);
    let a = &member(&b, "analyst").totals;
    assert_eq!((a.turns, a.interrupted, a.turns_without_tokens, a.total_tokens), (1, 1, 1, 0), "{a:?}");
    assert_eq!(a.token_coverage(), switchyard_tasks::usage::Coverage::Unavailable);
    assert!(
        p.contains("- Tokens: at least 120 measured (1 turn reported no counts) of 10,000,000 (0%)"),
        "{p}"
    );
    assert!(
        p.contains("analyst token counts unavailable, no cost reported (1 turn)"),
        "unavailable, not 0: {p}"
    );
}

// ADR 0053: usage attribution and the team's budget.

fn breakdown(o: &OrganizationInfo) -> switchyard_tasks::usage::Breakdown {
    o.usage.breakdown.clone().expect("organizations.get carries the usage breakdown")
}

fn member<'a>(
    b: &'a switchyard_tasks::usage::Breakdown,
    agent: &str,
) -> &'a switchyard_tasks::usage::UsageRow {
    b.members
        .iter()
        .find(|r| r.agent.as_deref() == Some(agent))
        .unwrap_or_else(|| panic!("no row for {agent}: {b:#?}"))
}

/// The journal's own sum of reported tokens and estimates, independent of the
/// attribution code: the only team in this Core is the one under test.
async fn journal_sum(f: &Fixture) -> (u64, f64, u32) {
    let turns = f
        .client
        .call::<EventsList>(EventsListParams {
            event_types: vec!["agent.turn_completed".into()],
            limit: Some(1000),
            ..Default::default()
        })
        .await
        .unwrap()
        .events;
    let tokens = turns.iter().filter_map(|e| e.payload["usage"]["total_tokens"].as_u64()).sum();
    let cost = turns.iter().filter_map(|e| e.payload["turn_cost_usd"].as_f64()).sum();
    (tokens, cost, turns.len() as u32)
}

async fn start_led_by(f: &Fixture, task: Uuid, provider: &str) {
    f.client
        .call::<WorkflowsStart>(WorkflowsStartParams {
            task_id: task,
            overrides: Default::default(),
            workspace_id: None,
            definition: Some("organization".into()),
            lead: Some(RoleBinding { provider: provider.into(), model: None }),
        })
        .await
        .unwrap();
}

/// Two members on two providers and two tasks, a failed and retried member
/// turn in a resumed session, and the lead's turns: each turn is counted once,
/// with its member, role, team task, provider and model; members and models
/// add up to the mission total, which is the journal's own sum and the task's
/// usage. Cached input is part of input; Codex's turns have no cost estimate
/// (unavailable, not $0); the lead gets one line of it.
#[tokio::test]
async fn usage_is_attributed_to_members_tasks_and_models_and_adds_up() {
    let f = fixture().await;
    no_review_required(&f).await;
    let audit = json!({ "investigate": [{ "report": audit_report() }] });
    let check = json!({ "investigate": [{ "fail": "max_turns" }, { "report": audit_report() }] });
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "Two analysts", "agents": [
            { "key": "analyst", "title": "Analyst", "kind": "specialist", "responsibility": "r", "scope": ["src"], "provider": "codex" },
            { "key": "checker", "title": "Checker", "kind": "specialist", "responsibility": "r", "scope": ["src"], "provider": "claude_code" }],
            "tasks": [
                { "key": "audit", "title": "Audit", "work": "investigation", "owner": "analyst", "scope": ["src"],
                  "description": format!("Audit; change nothing. {}", script(&audit)) },
                { "key": "check", "title": "Check", "work": "investigation", "owner": "checker", "scope": ["src"],
                  "depends_on": ["audit"], "description": format!("Check; change nothing. {}", script(&check)) }] })),
        directive(json!({ "summary": "Audit assessed.", "assessments": [{ "task": "audit", "verdict": "accept" }] })),
        directive(json!({ "summary": "Both assessed.", "assessments": [{ "task": "check", "verdict": "accept" }],
            "escalate": { "to": "user", "question": "Next?" } })),
    ]});
    let task = create_task(&f, format!("Two audits. {}", script(&lead))).await;
    start_led_by(&f, task, "claude_code").await;
    let (o, d) = wait_org(&f, task, "the lead's question", |o, _| o.question.is_some()).await;
    let b = breakdown(&o);

    let lead_key = o.agents.iter().find(|a| a.reports_to.is_none()).map(|a| a.key.clone()).unwrap();
    let lead = member(&b, &lead_key);
    assert_eq!((lead.roles.clone(), lead.provider.as_str()), (vec!["lead".to_owned()], "claude_code"));
    assert_eq!((lead.totals.turns, lead.totals.completed, lead.totals.total_tokens), (3, 3, 300), "{lead:?}");
    // ADR 0059: every supervision turn is a fresh session (the prompt is the
    // whole state), so no turn resends the earlier turns' history.
    let lead_sessions: std::collections::BTreeSet<_> = b
        .sessions
        .iter()
        .filter(|s| s.owner.agent.as_deref() == Some(lead_key.as_str()))
        .map(|s| s.session_id)
        .collect();
    assert_eq!(lead_sessions.len(), 3, "one session per supervision turn: {:?}", b.sessions);
    assert!(lead.totals.estimated_cost_usd.is_some_and(|c| c > 0.0));

    let analyst = member(&b, "analyst");
    assert_eq!(
        (analyst.provider.as_str(), analyst.roles.clone(), analyst.tasks.clone()),
        ("codex", vec!["investigate".to_owned()], vec!["audit".to_owned()])
    );
    let t = &analyst.totals;
    assert_eq!((t.input_tokens, t.cached_input_tokens, t.output_tokens, t.total_tokens), (100, 40, 20, 120));
    assert_eq!(
        (t.estimated_cost_usd, t.turns_without_cost),
        (None, 1),
        "Codex reports no cost: unavailable, not $0"
    );

    let checker = member(&b, "checker");
    assert_eq!(checker.tasks, vec!["check".to_owned()]);
    let t = &checker.totals;
    assert_eq!((t.turns, t.failed, t.completed, t.retried), (2, 1, 1, 1), "{checker:?}");
    assert_eq!((t.total_tokens, t.unsuccessful_tokens, t.retried_tokens), (200, 100, 100));
    assert_eq!((t.input_tokens, t.cached_input_tokens), (160, 120), "cached input is part of input");

    // Every way of adding up gives the same mission total, and it is the journal's.
    let sum =
        |rows: &[switchyard_tasks::usage::UsageRow]| rows.iter().map(|r| r.totals.total_tokens).sum::<u64>();
    assert_eq!(sum(&b.members), b.total.total_tokens);
    assert_eq!(sum(&b.models), b.total.total_tokens);
    let (tokens, cost, turns) = journal_sum(&f).await;
    assert_eq!((b.total.total_tokens, b.total.turns), (tokens, turns));
    assert!((b.total.estimated_cost_usd.unwrap() - cost).abs() < 1e-9);
    assert_eq!(o.usage.tokens, tokens, "the budget figure is the measured total");
    let u = d.usage;
    assert_eq!(
        (u.total_tokens, u.totals.unwrap()),
        (tokens, b.total.clone()),
        "the task's usage is the mission's"
    );
    // The retry is a fresh session (ADR 0062): each of the checker's turns is
    // its own session, each counted once (the journal count above includes both).
    let parts: Vec<_> = b.sessions.iter().filter(|s| s.owner.agent.as_deref() == Some("checker")).collect();
    assert_eq!(parts.len(), 2, "{parts:?}");
    assert_ne!(parts[0].session_id, parts[1].session_id, "the retry started a fresh session");
    assert_eq!(
        parts.iter().map(|s| (s.totals.failed, s.totals.retried)).collect::<Vec<_>>(),
        vec![(1, 0), (0, 1)]
    );

    // The lead gets a compact budget section (ADR 0057), not the history.
    // Rendered before the lead's third turn: two lead turns, one analyst turn,
    // two checker turns, under the default budget.
    let p = supervision_prompts(task).last().cloned().unwrap();
    let budget = &p[p.find("## Budget\n").unwrap_or_else(|| panic!("{p}"))..];
    let budget = &budget[..budget[3..].find("\n## ").map_or(budget.len(), |i| i + 3)];
    let line = |prefix: &str| {
        budget
            .lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix}: {budget}"))
            .to_owned()
    };
    assert_eq!(
        line("- Tokens:"),
        // ADR 0058: the fake Claude reports cache writes, the fake Codex does not, so
        // the rest of the input may still hold some: it is not called uncached.
        "- Tokens: 520 measured of 10,000,000 (0%), 9,999,480 left. Of these: 100 other input (may include cache \
         writes), 40 cache writes, 280 cached input (context read again), 100 output."
    );
    let cost = line("- Cost:");
    assert!(cost.contains("of $25.00 (0%), an API-price estimate of Claude's turns"), "{cost}");
    assert!(
        cost.ends_with("1 turn (Codex and Gemini report no cost) is not in it, so it is a lower bound."),
        "{cost}"
    );
    let members = line("- By member:");
    assert!(members.contains("analyst 120 tokens, no cost reported (1 turn)"), "{members}");
    assert!(members.contains("checker 200 tokens, $"), "{members}");
    assert!(budget.contains("do not ask members for usage"), "{budget}");
    assert!(!budget.contains("Warning") && !budget.contains("Spent"), "{budget}");
    assert!(budget.len() < 1_000, "compact: {budget}");
    assert!(
        !p.contains("Usage so far:") && !p.contains("cached_input_tokens"),
        "no raw history in the prompt"
    );
}

/// A failed lead turn uses the team's token budget like any other turn: with a
/// limit of 150 tokens, the failed turn (100) and the next one (100) spend it,
/// and the work the second turn planned never starts.
#[tokio::test]
async fn a_failed_lead_turn_counts_against_the_token_budget() {
    let f = fixture().await;
    no_review_required(&f).await;
    f.client
        .call::<OrganizationsSetSettings>(OrganizationsSetSettingsParams {
            project_id: f.project_id,
            limits: Some(json!({ "max_tokens": 150 })),
            estimates: None,
            overrides: None,
        })
        .await
        .unwrap();
    let analyst = json!({ "investigate": [{ "report": audit_report() }] });
    let lead = json!({ "supervise": [
        { "fail": "max_turns" },
        directive(json!({ "summary": "One analyst", "agents": [
            { "key": "analyst", "title": "Analyst", "kind": "specialist", "responsibility": "r", "scope": ["src"], "provider": "codex" }],
            "tasks": [{ "key": "audit", "title": "Audit", "work": "investigation", "owner": "analyst", "scope": ["src"],
                "description": format!("Audit. {}", script(&analyst)) }] })),
    ]});
    let task = create_task(&f, format!("Budgeted. {}", script(&lead))).await;
    start_led_by(&f, task, "claude_code").await;
    let limit = |o: &OrganizationInfo| o.reason.as_deref().is_some_and(|r| r.contains("token limit"));
    let (o, _) = wait_org(&f, task, "a wait", |o, _| o.status == "waiting").await;
    if !limit(&o) {
        // The failed turn stopped the team for the user: resume it once.
        f.client
            .call::<switchyard_protocol::methods::WorkflowsResume>(TaskIdParams { task_id: task })
            .await
            .unwrap();
    }
    let (o, _) = wait_org(&f, task, "the token limit", |o, _| o.status == "waiting" && limit(o)).await;
    let reason = o.reason.clone().unwrap();
    assert!(reason.contains("token limit (200 tokens measured)"), "{reason}");
    let b = breakdown(&o);
    let lead = &b.members.iter().find(|r| r.roles == vec!["lead".to_owned()]).unwrap().totals;
    assert_eq!(
        (lead.turns, lead.failed, lead.total_tokens, lead.unsuccessful_tokens),
        (2, 1, 200, 100),
        "{lead:?}"
    );
    assert_eq!(b.total.total_tokens, journal_sum(&f).await.0);
    // The planned work did not start.
    let audit = o.tasks.iter().find(|t| t.key == "audit").unwrap();
    assert_eq!(detail(&f, audit.task_id.unwrap()).await.assignments.len(), 0, "{audit:?}");
}

// --- ADR 0057: default budgets ------------------------------------------------------

/// ADR 0057 acceptance. A new team gets the default cost budget besides the
/// project's token budget; at 80% the user (journal) and the lead (its budget
/// section) are warned once; at 100% new work stops. Neither a project settings
/// change, Resume, nor a Core restart lifts or resets the budget, and a raise on
/// a stale revision is refused. Only the user's explicit raise continues the
/// team, from where it stopped.
#[tokio::test]
async fn the_budget_warns_stops_and_continues_only_on_the_users_explicit_raise() {
    use switchyard_protocol::methods::{OrganizationsSetBudget, OrganizationsSetBudgetParams};
    let mut f = fixture().await;
    no_review_required(&f).await;
    let settings = |max_tokens: u64| OrganizationsSetSettingsParams {
        project_id: f.project_id,
        limits: Some(json!({ "max_tokens": max_tokens })),
        estimates: None,
        overrides: None,
    };
    f.client.call::<OrganizationsSetSettings>(settings(250)).await.unwrap();
    let analyst = json!({ "investigate": [{ "report": audit_report() }] });
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One analyst", "agents": [
            { "key": "analyst", "title": "Analyst", "kind": "specialist", "responsibility": "r", "scope": ["src"], "provider": "codex" }],
            "tasks": [{ "key": "audit", "title": "Audit", "work": "investigation", "owner": "analyst", "scope": ["src"],
                "description": format!("Audit. {}", script(&analyst)) }] })),
        directive(json!({ "summary": "Audit accepted; one more look.", "assessments": [{ "task": "audit", "verdict": "accept" }],
            "tasks": [{ "key": "recheck", "title": "Recheck", "work": "investigation", "owner": "analyst", "scope": ["src"],
                "continues": "audit", "description": format!("Recheck. {}", script(&analyst)) }] })),
        directive(json!({ "summary": "Both assessed.", "assessments": [{ "task": "recheck", "verdict": "accept" }],
            "escalate": { "to": "user", "question": "Next?" } })),
    ]});
    let task = create_task(&f, format!("Budgeted. {}", script(&lead))).await;
    start_led_by(&f, task, "claude_code").await;

    // Lead 100 + analyst 120 = 220 of 250 (88%): warned; the lead's next turn
    // (100) spends it, and the recheck it planned does not start.
    let spent = |o: &OrganizationInfo| o.status == "waiting" && o.usage.budget_spent;
    let (o, _) = wait_org(&f, task, "the spent budget", |o, _| spent(o)).await;
    assert_eq!(
        (o.limits["max_tokens"].as_u64(), o.limits["max_cost_usd"].as_f64()),
        (Some(250), Some(25.0)),
        "the project's token budget, and the default cost budget: {}",
        o.limits
    );
    assert_eq!((o.usage.tokens, o.usage.tokens_percent, o.usage.budget_revision), (320, Some(128), 0));
    assert!(o.reason.as_deref().unwrap().contains("Raise this team's budget to continue."), "{:?}", o.reason);
    let warnings = events(&f, "organization.budget_warning").await;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(
        warnings[0]["payload"]["text"],
        "The team has used 88% of its token budget. At 100% it stops until you raise the budget."
    );
    let p = supervision_prompts(task).last().cloned().unwrap();
    assert!(p.contains("- Tokens: 220 measured of 250 (88%), 30 left."), "{p}");
    assert!(p.contains("- Warning: 80% or more of a budget is used."), "{p}");
    let recheck = o.tasks.iter().find(|t| t.key == "recheck").unwrap();
    assert_eq!(detail(&f, recheck.task_id.unwrap()).await.assignments.len(), 0, "no new work at 100%");

    // No silent raise or reset: the project's settings, Resume, a restart.
    f.client.call::<OrganizationsSetSettings>(settings(1_000_000)).await.unwrap();
    f.client.call::<switchyard_protocol::methods::WorkflowsResume>(TaskIdParams { task_id: task }).await.ok();
    tokio::time::sleep(Duration::from_millis(500)).await;
    f.core.restart().await;
    let (client, _rx) = f.core.connect().await;
    f.client = client;
    let o = org(&f, task).await;
    assert!(spent(&o), "{} {:?}", o.status, o.reason);
    assert_eq!((o.limits["max_tokens"].as_u64(), o.usage.budget_revision), (Some(250), 0));
    assert_eq!(detail(&f, recheck.task_id.unwrap()).await.assignments.len(), 0);

    // A raise must name the revision the user saw.
    let raise = |max_tokens: u64, expected_revision: u32| OrganizationsSetBudgetParams {
        task_id: task,
        max_cost_usd: None,
        max_tokens: Some(max_tokens),
        expected_revision,
    };
    let stale = f.client.call::<OrganizationsSetBudget>(raise(5_000, 1)).await.unwrap_err();
    assert!(stale.to_string().contains("budget changed since you looked at it"), "{stale}");
    assert!(f.client.call::<OrganizationsSetBudget>(raise(0, 0)).await.is_err(), "a budget is positive");
    assert!(events(&f, "organization.budget_changed").await.is_empty());

    let o = f.client.call::<OrganizationsSetBudget>(raise(5_000, 0)).await.unwrap().organization.unwrap();
    assert_eq!((o.limits["max_tokens"].as_u64(), o.usage.budget_revision), (Some(5_000), 1));
    assert!(!o.usage.budget_spent && o.status == "running", "{} {:?}", o.status, o.reason);
    let changed = events(&f, "organization.budget_changed").await;
    assert_eq!(changed.len(), 1);
    assert_eq!(
        changed[0]["payload"],
        json!({ "before": { "max_cost_usd": 25.0, "max_tokens": 250 },
                "after": { "max_cost_usd": 25.0, "max_tokens": 5_000 }, "revision": 1, "by": "user" })
    );
    // The team continues from where it stopped: the recheck runs, then the lead.
    let (o, _) = wait_org(&f, task, "the lead's question", |o, _| o.question.is_some()).await;
    assert_eq!(o.usage.tokens, journal_sum(&f).await.0);
    let p = supervision_prompts(task).last().cloned().unwrap();
    assert!(p.contains("- Tokens: 440 measured of 5,000 (8%), 4,560 left."), "{p}");
    assert!(!p.contains("- Spent") && !p.contains("- Warning"), "{p}");
    assert_eq!(events(&f, "organization.budget_warning").await.len(), 1, "no warning under the new budget");
}

/// A turn whose CLI died mid-turn has no recorded end: it is one turn without
/// usage (unavailable, not 0), the retry after it is counted as a retry, and
/// the total is a lower bound.
#[tokio::test]
async fn a_turn_without_a_recorded_end_is_counted_as_unavailable_usage() {
    let f = fixture().await;
    no_review_required(&f).await;
    let worker = json!({ "investigate": [{ "crash": true }, { "report": audit_report() }] });
    let (_, o, _) = one_analyst_on(&f, "claude_code", worker).await;
    let b = breakdown(&o);
    let a = &member(&b, "analyst").totals;
    assert_eq!((a.turns, a.unrecorded, a.completed, a.retried), (2, 1, 1, 1), "{a:?}");
    assert_eq!((a.turns_without_tokens, a.total_tokens, a.retried_tokens), (1, 100, 100));
    assert_eq!(a.token_coverage(), switchyard_tasks::usage::Coverage::Partial);
    assert_eq!(b.total.total_tokens, journal_sum(&f).await.0);
}

// --- ADR 0054: the team's supervisory picture --------------------------------------

/// ADR 0054 acceptance: a member that runs the same failing command three times
/// with nothing changed between them is shown to the lead as repeating, an
/// inference with Switchyard's own evidence (the command, its exit code, when),
/// in the "Team status" section before the items to decide on. `organizations.get`
/// carries the same signal, and the picture is the same after a Core restart (it
/// is rebuilt from the journal).
#[tokio::test]
async fn the_lead_sees_a_repeating_failing_command_with_its_evidence_across_a_restart() {
    use switchyard_tasks::organization::status::{Basis, Signal, WorkState};
    let mut f = fixture().await;
    let turn = json!({ "tools": ["cmd:fail 1", "cmd:fail 1", "cmd:fail 1"], "report": audit_report() });
    let (task, o, p) = one_analyst(&f, json!({ "investigate": [turn] })).await;
    let team = p.find("## Team status").expect("the lead's prompt has a team status");
    assert!(team < p.find("## What needs your attention now").unwrap(), "before the items to decide on");
    let line = p.lines().find(|l| l.contains("repeats a failing command")).unwrap_or_else(|| panic!("{p}"));
    assert!(
        line.starts_with(
            "- [inference] audit (analyst) repeats a failing command: `fail 1` failed 3 times in a row (exit code 1)"
        ),
        "{line}"
    );
    assert!(line.contains("with no file change and no other successful command between them"), "{line}");
    let member = p.lines().find(|l| l.starts_with("- analyst (codex")).unwrap_or_else(|| panic!("{p}"));
    assert!(member.contains("audit reported — its claims are unverified until you check them"), "{member}");
    assert!(member.contains("(3 commands in its last turn, 3 failed)"), "{member}");
    assert!(
        member.contains("120 tokens measured in 1 turn(s)"),
        "the analyst's own usage (ADR 0053): {member}"
    );
    // No invented progress percentages in the team status (the budget section's
    // percentages are measured usage, ADR 0057).
    let section = &p[team..];
    let section = &section[..section[3..].find("\n## ").map_or(section.len(), |i| i + 3)];
    assert!(!section.contains('%'), "no invented percentages: {section}");

    let ts = o.team_status.clone().expect("organizations.get carries the team status");
    let audit = ts.tasks.iter().find(|t| t.task == "audit").unwrap();
    assert!(
        matches!(&audit.state, WorkState::Ended { .. }),
        "a member whose turn ended is not active: {audit:?}"
    );
    assert!(matches!(&audit.signals[0], Signal::Repeating { count: 3, .. }), "{audit:?}");
    let looped = ts.attention.iter().find(|a| a.task.as_deref() == Some("audit")).unwrap();
    assert_eq!(looped.basis, Basis::Inference);

    f.core.restart().await;
    let (client, _rx) = f.core.connect().await;
    f.client = client;
    let again = org(&f, task).await.team_status.unwrap();
    assert_eq!(again.tasks, ts.tasks, "the same picture after a restart");
    assert_eq!(again.attention, ts.attention);
}

/// ADR 0054, the false positives: a test re-run after each fix (a file changed
/// between the runs) and a command that succeeds every time are not loops, and
/// the lead is told that nothing needs attention.
#[tokio::test]
async fn repeated_commands_with_changes_between_or_that_succeed_are_not_loops() {
    let f = fixture().await;
    let turn = json!({ "tools": [
        "cmd:fail 1", "write:src/fix1.txt", "cmd:fail 1", "write:src/fix2.txt", "cmd:fail 1",
        "cmd:echo ok", "cmd:echo ok", "cmd:echo ok", "cmd:echo ok",
    ], "report": audit_report() });
    let (_, o, p) = one_analyst(&f, json!({ "investigate": [turn] })).await;
    assert!(!p.contains("repeats a failing command"), "{p}");
    assert!(p.contains("Needs attention: nothing Switchyard can see."), "{p}");
    let ts = o.team_status.unwrap();
    let audit = ts.tasks.iter().find(|t| t.task == "audit").unwrap();
    assert!(audit.signals.is_empty(), "{audit:?}");
    assert_eq!((audit.commands, audit.failed_commands), (7, 3), "{audit:?}");
}

/// ADR 0054: the same with Gemini, whose ledger entries carry no approval
/// options: its edits between the runs still count as file changes.
#[tokio::test]
async fn gemini_edits_between_failing_runs_are_not_a_loop() {
    let f = fixture().await;
    let turn = json!({ "tools": ["cmd:fail 1", "write:src/fix1.txt", "cmd:fail 1", "write:src/fix2.txt", "cmd:fail 1"],
        "report": audit_report() });
    let (_, o, p) = one_analyst_on(&f, "gemini", json!({ "investigate": [turn] })).await;
    assert!(!p.contains("repeats a failing command"), "{p}");
    let ts = o.team_status.unwrap();
    let audit = ts.tasks.iter().find(|t| t.task == "audit").unwrap();
    assert!(audit.signals.is_empty(), "{audit:?}");
    assert_eq!((audit.commands, audit.failed_commands), (3, 3), "the two edits are file changes: {audit:?}");
}

// ADR 0055: supervised intervention.

/// A fixture whose watchdog looks often, with short silence and long-command limits.
async fn watched() -> Fixture {
    fixture_with(|c| {
        c.watchdog_interval = Duration::from_millis(100);
        c.watchdog_limits.silent_ms = 60_000;
        c.watchdog_limits.long_command_ms = 800;
    })
    .await
}

fn interventions(o: &OrganizationInfo) -> &[switchyard_tasks::organization::intervene::Intervention] {
    &o.interventions
}

async fn intervention_events(f: &Fixture) -> Vec<(String, String)> {
    events(f, "organization.intervention")
        .await
        .iter()
        .map(|e| {
            (
                e["payload"]["kind"].as_str().unwrap().to_owned(),
                e["payload"]["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// A member that keeps running the same failing command with nothing changed
/// is interrupted once, by Switchyard's own bounded rule; the lead reviews the
/// interrupted work. The tool request still waiting in that turn was asked
/// through the policy and is never approved by the intervention.
#[tokio::test]
async fn a_member_repeating_a_failing_command_is_interrupted_once_and_the_lead_decides() {
    use switchyard_tasks::organization::intervene::{Requester, Signal, Status};
    let f = watched().await;
    let bash = |c: &str| format!("tool:Bash|{}", json!({ "command": c }));
    let turn =
        json!({ "tools": [bash("fail 1"), bash("fail 1"), bash("fail 1"), HOLD], "report": audit_report() });
    let (_, o, p) = one_analyst_on(&f, "claude_code", json!({ "investigate": [turn] })).await;
    let i = interventions(&o);
    assert_eq!(i.len(), 1, "{i:?}");
    assert_eq!(i[0].requested_by, Requester::Core { signal: Signal::Repeating });
    assert_eq!(i[0].status, Status::Executed, "{:?}", i[0]);
    assert!(i[0].decided_by.as_deref().unwrap().contains("automatic"), "{:?}", i[0]);
    assert!(i[0].evidence[0].contains("`fail 1` failed 3 times"), "{:?}", i[0].evidence);
    assert_eq!(
        intervention_events(&f).await,
        vec![("interrupt".into(), "approved".into()), ("interrupt".into(), "executed".into())]
    );
    assert_eq!(o.tasks.iter().find(|t| t.key == "audit").unwrap().report_state, "interrupted");
    assert!(p.contains("Switchyard interrupted Analyst's turn"), "the lead is told why:\n{p}");
    // The held request asked (the policy was not bypassed) and was not approved.
    let approvals = f
        .client
        .call::<switchyard_protocol::methods::ApprovalsList>(
            switchyard_protocol::methods::ApprovalsListParams {
                project_id: Some(f.project_id),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .approvals;
    assert!(!approvals.is_empty(), "the held tool request asked");
    assert!(
        approvals.iter().all(|a| a.status != switchyard_agents::ApprovalStatus::Approved),
        "{approvals:?}"
    );
}

/// A team whose single analyst runs `tools` and reports; the lead then asks the user.
async fn analyst_team(f: &Fixture, tools: Vec<String>) -> Uuid {
    no_review_required(f).await;
    f.client
        .call::<PoliciesSetAutoMode>(PoliciesSetAutoModeParams {
            project_id: f.project_id,
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    let analyst = json!({ "investigate": [{ "tools": tools, "report": audit_report() }] });
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One analyst", "agents": [
            { "key": "analyst", "title": "Analyst", "kind": "specialist", "responsibility": "r", "scope": ["src"],
              "provider": "claude_code" }],
            "tasks": [{ "key": "audit", "title": "Audit", "work": "investigation", "owner": "analyst", "scope": ["src"],
                "description": format!("Audit; change nothing. {}", script(&analyst)) }] })),
        directive(json!({ "summary": "Assessed.", "escalate": { "to": "user", "question": "Next?" } })),
    ]});
    let task = create_task(f, format!("Audit. {}", script(&lead))).await;
    start(f, task).await;
    task
}

async fn decide_intervention(
    f: &Fixture,
    task: Uuid,
    id: u32,
    approve: bool,
) -> Result<OrganizationInfo, String> {
    f.client
        .call::<switchyard_protocol::methods::OrganizationsDecideIntervention>(
            switchyard_protocol::methods::OrganizationsDecideInterventionParams {
                task_id: task,
                id,
                approve,
            },
        )
        .await
        .map(|r| r.organization.unwrap())
        .map_err(|e| format!("{e:?}"))
}

/// A long command is never interrupted for its duration alone: Switchyard
/// proposes it with the evidence and what would happen; only the user's
/// approval interrupts the turn.
#[tokio::test]
async fn a_long_command_is_only_proposed_and_the_users_approval_interrupts_it() {
    use switchyard_tasks::organization::intervene::{Requester, Signal, Status};
    let f = watched().await;
    let task = analyst_team(&f, vec![format!("tool:Bash|{}", json!({ "command": "sleep 3000" }))]).await;
    let (o, _) = wait_org(&f, task, "the proposal", |o, _| !o.interventions.is_empty()).await;
    let i = &interventions(&o)[0];
    assert_eq!(
        (i.status, i.requested_by.clone()),
        (Status::AwaitingApproval, Requester::Core { signal: Signal::LongCommand })
    );
    assert!(i.evidence[0].contains("`sleep 3000` has run for"), "{:?}", i.evidence);
    assert!(i.consequences.contains("stay in the workspace"), "{}", i.consequences);
    assert!(o.tasks.iter().any(|t| t.key == "audit" && t.state == "working"), "nothing was interrupted yet");
    let o = decide_intervention(&f, task, i.id, true).await.unwrap();
    assert_eq!(interventions(&o)[0].status, Status::Approved);
    let (o, _) = wait_org(&f, task, "the lead's question", |o, _| o.question.is_some()).await;
    let i = &interventions(&o)[0];
    assert_eq!((i.status, i.decided_by.as_deref()), (Status::Executed, Some("the user")), "{i:?}");
    assert_eq!(o.tasks.iter().find(|t| t.key == "audit").unwrap().report_state, "interrupted");
    // Deciding again the same way is the same decision; the opposite is refused.
    assert!(decide_intervention(&f, task, i.id, true).await.is_ok());
    assert!(decide_intervention(&f, task, i.id, false).await.unwrap_err().contains("already executed"));
}

/// The race: the member's command finishes and its turn reports while the
/// proposal waits. The proposal is withdrawn and a late approval does nothing.
#[tokio::test]
async fn a_proposal_whose_turn_ends_first_is_withdrawn_and_a_late_approval_does_nothing() {
    use switchyard_tasks::organization::intervene::Status;
    let f = watched().await;
    let task = analyst_team(&f, vec![format!("tool:Bash|{}", json!({ "command": "sleep 1500" }))]).await;
    wait_org(&f, task, "the proposal", |o, _| !o.interventions.is_empty()).await;
    let (o, _) = wait_org(&f, task, "the lead's question", |o, _| o.question.is_some()).await;
    let i = &interventions(&o)[0];
    assert_eq!(i.status, Status::Withdrawn, "{i:?}");
    assert!(i.outcome.as_deref().unwrap().contains("before a decision"), "{i:?}");
    assert_eq!(
        o.tasks.iter().find(|t| t.key == "audit").unwrap().report_state,
        "reported",
        "the work stands"
    );
    let err = decide_intervention(&f, task, i.id, true).await.unwrap_err();
    assert!(err.contains("already withdrawn"), "{err}");
}

/// The lead asks for a retry of failed work: it waits for the user, survives a
/// Core restart, and runs only after the user approves it. The retried turn
/// still asks for what the policy asks.
/// A team that waits only for the user's decision on a proposed intervention is
/// not diagnosed: the user's answer is the way on (2026-12-08: a diagnosis of
/// such a wait spent 127k tokens and changed nothing).
#[tokio::test]
async fn a_wait_for_the_users_decision_on_an_intervention_is_not_diagnosed() {
    let f = fixture_with(|c| {
        c.watchdog_interval = Duration::from_millis(100);
        c.watchdog_limits.diagnose_after_ms = 0;
    })
    .await;
    no_review_required(&f).await;
    let analyst = json!({ "investigate": [{ "tools": [] }, { "tools": [] }] });
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One analyst", "agents": [
            { "key": "analyst", "title": "Analyst", "kind": "specialist", "responsibility": "r", "scope": ["src"],
              "provider": "claude_code" }],
            "tasks": [{ "key": "audit", "title": "Audit", "work": "investigation", "owner": "analyst", "scope": ["src"],
                "description": format!("Audit; change nothing. {}", script(&analyst)) }] })),
        directive(json!({ "summary": "The analyst failed twice; ask the user for one more attempt.",
            "interventions": [{ "kind": "retry", "task": "audit", "reason": "both turns ended without a report",
                "evidence": "Switchyard: two turns, no report block" }] })),
    ]});
    let task = create_task(&f, format!("Audit. {}", script(&lead))).await;
    start(&f, task).await;
    let (o, _) = wait_org(&f, task, "the retry proposal", |o, _| o.status == "waiting").await;
    assert!(o.reason.as_deref().unwrap().contains("wait for your decision"), "{:?}", o.reason);
    // Many watchdog passes later, no diagnosis session was even started.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let diagnoses = f
        .client
        .call::<EventsList>(EventsListParams {
            event_types: vec!["agent.turn_started".into()],
            limit: Some(1000),
            ..Default::default()
        })
        .await
        .unwrap()
        .events
        .into_iter()
        .filter(|e| e.payload["prompt"].as_str().is_some_and(|p| p.contains("SWITCHYARD DIAGNOSIS")))
        .count();
    assert_eq!(diagnoses, 0);
    assert!(events(&f, "task.diagnosed").await.is_empty());
}

#[tokio::test]
async fn a_leads_retry_waits_for_the_user_across_a_restart_and_the_policy_still_asks() {
    use switchyard_tasks::organization::intervene::{Requester, Status};
    let mut f = fixture().await;
    no_review_required(&f).await;
    let analyst = json!({ "investigate": [
        { "tools": [] }, { "tools": [] },
        { "tools": [HOLD], "report": audit_report() },
    ]});
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One analyst", "agents": [
            { "key": "analyst", "title": "Analyst", "kind": "specialist", "responsibility": "r", "scope": ["src"],
              "provider": "claude_code" }],
            "tasks": [{ "key": "audit", "title": "Audit", "work": "investigation", "owner": "analyst", "scope": ["src"],
                "description": format!("Audit; change nothing. {}", script(&analyst)) }] })),
        directive(json!({ "summary": "The analyst failed twice; ask the user for one more attempt.",
            "interventions": [{ "kind": "retry", "task": "audit", "reason": "both turns ended without a report",
                "evidence": "Switchyard: two turns, no report block" }] })),
        directive(json!({ "summary": "Assessed.", "escalate": { "to": "user", "question": "Next?" } })),
    ]});
    let task = create_task(&f, format!("Audit. {}", script(&lead))).await;
    start(&f, task).await;
    let (o, _) = wait_org(&f, task, "the retry proposal", |o, _| o.status == "waiting").await;
    let i = &interventions(&o)[0];
    assert_eq!(
        (i.kind.as_str(), i.status, i.requested_by.clone()),
        ("retry", Status::AwaitingApproval, Requester::Supervisor { agent: "lead".into() })
    );
    assert!(o.reason.as_deref().unwrap().contains("wait for your decision"), "{:?}", o.reason);
    let turns_before = detail(&f, o.tasks.iter().find(|t| t.key == "audit").unwrap().task_id.unwrap())
        .await
        .assignments
        .len();

    f.core.restart().await;
    let (client, _rx) = f.core.connect().await;
    f.client = client;
    let o = org(&f, task).await;
    assert_eq!(interventions(&o)[0].status, Status::AwaitingApproval, "the proposal survives a restart");

    let o = decide_intervention(&f, task, interventions(&o)[0].id, true).await.unwrap();
    assert_eq!(interventions(&o)[0].status, Status::Executed);
    assert_eq!(o.status, "running", "the team waited only for this decision: it continues");
    let audit_id = o.tasks.iter().find(|t| t.key == "audit").unwrap().task_id.unwrap();
    // The retried turn runs and its held tool request asks.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let pending = f
            .client
            .call::<switchyard_protocol::methods::ApprovalsList>(
                switchyard_protocol::methods::ApprovalsListParams {
                    project_id: Some(f.project_id),
                    status: Some(switchyard_agents::ApprovalStatus::Pending),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .approvals;
        if !pending.is_empty() {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "the retried turn never asked");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(detail(&f, audit_id).await.assignments.len(), turns_before + 1, "one more turn");
}

/// The user's own interventions: a cancel or reassign waits for the running
/// turn (interrupt it first); a reassign keeps the task's history; a cancel
/// leaves no active assignment.
#[tokio::test]
async fn the_users_interrupt_reassign_and_cancel_keep_history_and_leave_nothing_running() {
    use switchyard_protocol::methods::{OrganizationsIntervene, OrganizationsInterveneParams};
    use switchyard_tasks::organization::intervene::{Kind, Status};
    let f = fixture().await;
    no_review_required(&f).await;
    let analyst = json!({ "investigate": [{ "tools": [HOLD], "report": audit_report() }] });
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "Two analysts", "agents": [
            { "key": "analyst", "title": "Analyst", "kind": "specialist", "responsibility": "r", "scope": ["src"],
              "provider": "claude_code" },
            { "key": "backup", "title": "Backup analyst", "kind": "specialist", "responsibility": "r", "scope": ["src"],
              "provider": "claude_code" }],
            "tasks": [{ "key": "audit", "title": "Audit", "work": "investigation", "owner": "analyst", "scope": ["src"],
                "description": format!("Audit; change nothing. {}", script(&analyst)) }] })),
        directive(json!({ "summary": "Interrupted; asking the user.", "escalate": { "to": "user", "question": "Next?" } })),
    ]});
    let task = create_task(&f, format!("Audit. {}", script(&lead))).await;
    start(&f, task).await;
    let (o, _) = wait_org(&f, task, "the analyst at work", |o, _| {
        o.tasks.iter().any(|t| t.key == "audit" && t.state == "working")
    })
    .await;
    let audit_id = o.tasks.iter().find(|t| t.key == "audit").unwrap().task_id.unwrap();
    // S6: `organizations.get` offers what a request would do: only the interrupt while it works.
    let offered = |o: &OrganizationInfo| -> Vec<(Kind, bool)> {
        let t = o.tasks.iter().find(|t| t.key == "audit").unwrap();
        t.actions.iter().map(|a| (a.kind, a.refused.is_none())).collect()
    };
    assert_eq!(
        offered(&o),
        vec![(Kind::Interrupt, true), (Kind::Retry, false), (Kind::Cancel, false), (Kind::Reassign, false)]
    );
    let call = |kind: Kind, to: Option<&str>| {
        f.client.call::<OrganizationsIntervene>(OrganizationsInterveneParams {
            task_id: task,
            kind,
            key: "audit".into(),
            to: to.map(str::to_owned),
            reason: Some("checking the controls".into()),
        })
    };
    let err = call(Kind::Cancel, None).await.unwrap_err();
    assert!(format!("{err:?}").contains("interrupt the turn first"), "{err:?}");
    call(Kind::Interrupt, None).await.unwrap();
    call(Kind::Interrupt, None).await.unwrap(); // a double click: one intervention
    let (o, _) = wait_org(&f, task, "the lead's question", |o, _| o.question.is_some()).await;
    assert_eq!(interventions(&o).len(), 1, "{:?}", interventions(&o));
    assert_eq!(interventions(&o)[0].status, Status::Executed);
    // The turn ended: retry, cancel and a reassignment to the backup are offered, and work.
    assert_eq!(
        offered(&o),
        vec![(Kind::Interrupt, false), (Kind::Retry, true), (Kind::Cancel, true), (Kind::Reassign, true)]
    );
    assert_eq!(o.tasks.iter().find(|t| t.key == "audit").unwrap().reassign_to, vec!["backup".to_owned()]);

    let o = call(Kind::Reassign, Some("backup")).await.unwrap().organization.unwrap();
    let audit = o.tasks.iter().find(|t| t.key == "audit").unwrap();
    assert_eq!((audit.owner.as_str(), audit.task_id), ("backup", Some(audit_id)));
    let history = detail(&f, audit_id).await.assignments;
    assert_eq!(history.len(), 1, "the interrupted turn stays in the task's history");

    let o = call(Kind::Cancel, None).await.unwrap().organization.unwrap();
    assert_eq!(o.tasks.iter().find(|t| t.key == "audit").unwrap().state, "cancelled");
    let d = detail(&f, audit_id).await;
    assert!(
        d.assignments.iter().all(|a| a.status != switchyard_tasks::AssignmentStatus::Active),
        "{:?}",
        d.assignments
    );
    let kinds: Vec<(String, String)> = intervention_events(&f).await;
    assert_eq!(
        kinds,
        vec![
            ("interrupt".into(), "approved".into()),
            ("interrupt".into(), "executed".into()),
            ("reassign".into(), "executed".into()),
            ("cancel".into(), "executed".into()),
        ]
    );
}

// --- ADR 0058: pause means stop ------------------------------------------------------

async fn pause(f: &Fixture, task: Uuid) {
    f.client
        .call::<switchyard_protocol::methods::WorkflowsPause>(TaskIdParams { task_id: task })
        .await
        .unwrap();
}

async fn resume(f: &Fixture, task: Uuid) {
    f.client
        .call::<switchyard_protocol::methods::WorkflowsResume>(TaskIdParams { task_id: task })
        .await
        .unwrap();
}

async fn wait_event(f: &Fixture, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(e) = events(f, "").await.into_iter().find(|e| pred(e)) {
            return e;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Pause interrupts a member's running turn at once (not when it ends): the
/// permission request the member makes after Core acknowledged the pause is
/// denied without evaluation, the tool never runs, the turn ends as
/// interrupted, nothing new starts, and on Resume the lead (not a rerun) gets
/// an account of the interrupted work.
#[tokio::test]
async fn pause_interrupts_a_running_member_and_resume_hands_the_turn_to_the_lead() {
    let f = fixture().await;
    let task = analyst_team(
        &f,
        vec![
            format!("tool:Bash|{}", json!({ "command": "sleep 1500" })),
            format!("tool:Write|{}", json!({ "file_path": "$CWD/src/after-pause.txt" })),
        ],
    )
    .await;
    wait_event(&f, "the member's command", |e| {
        e["type"] == "agent.tool_started" && e["payload"]["tool_name"] == "Bash"
    })
    .await;
    pause(&f, task).await;
    // Acknowledged at once, not when the turn ends: pausing while the process is stopped.
    let o = org(&f, task).await;
    assert_eq!(o.status, "pausing");
    assert!(o.reason.as_deref().unwrap().contains("interrupted"), "{:?}", o.reason);
    let (o, _) =
        wait_org(&f, task, "the interrupted turn", |o, _| o.interrupting == 0 && o.activity.kind == "idle")
            .await;
    assert_eq!(o.status, "paused", "an interruption never turns a pause into a wait");
    let audit = o.tasks.iter().find(|t| t.key == "audit").unwrap();
    assert_eq!(audit.report_state, "interrupted", "{audit:?}");
    // The boundary: the Write was asked after the acknowledgement; it was denied unevaluated.
    let warning = wait_event(&f, "the denial", |e| {
        e["type"] == "agent.warning"
            && e["payload"]["message"]
                .as_str()
                .is_some_and(|m| m.starts_with("Denied Write without evaluation"))
    })
    .await;
    assert!(warning["payload"]["message"].as_str().unwrap().contains("paused"));
    assert!(!workspace_of(&f, &o).join("src/after-pause.txt").exists(), "the tool never ran");
    let ended = events(&f, "task.assignment_ended").await;
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0]["payload"]["outcome"], "paused by the user");
    // Nothing new starts while paused.
    tokio::time::sleep(Duration::from_millis(700)).await;
    let o = org(&f, task).await;
    assert_eq!((o.status.as_str(), o.activity.kind.as_str()), ("paused", "idle"));
    assert_eq!(supervision_prompts(task).len(), 1, "no supervision turn while paused");
    assert_eq!(detail(&f, audit.task_id.unwrap()).await.assignments.len(), 1);
    // Resume: the lead decides; the interrupted work is not run again by itself.
    resume(&f, task).await;
    wait_org(&f, task, "the lead's question", |o, _| o.question.is_some()).await;
    let prompts = supervision_prompts(task);
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1].contains("paused by the user"), "the lead sees why the turn ended");
    assert_eq!(detail(&f, audit.task_id.unwrap()).await.assignments.len(), 1, "no automatic rerun");
}

/// Pause interrupts the lead's supervision turn too, and a restart keeps the
/// team paused; Resume asks the lead again.
#[tokio::test]
async fn pause_interrupts_the_lead_and_a_restart_keeps_the_team_paused() {
    let mut f = fixture().await;
    f.client
        .call::<PoliciesSetAutoMode>(PoliciesSetAutoModeParams {
            project_id: f.project_id,
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    let mut slow =
        directive(json!({ "summary": "Escalate", "escalate": { "to": "user", "question": "Never asked?" } }));
    slow["tools"] = json!([format!("tool:Bash|{}", json!({ "command": "sleep 20000" }))]);
    let lead = json!({ "supervise": [
        slow,
        directive(json!({ "summary": "Asked after resuming", "escalate": { "to": "user", "question": "Which language?" } })),
    ]});
    let task = create_task(&f, format!("Pause the lead. {}", script(&lead))).await;
    start_led_by(&f, task, "claude_code").await;
    wait_event(&f, "the lead's command", |e| {
        e["type"] == "agent.tool_started" && e["payload"]["tool_name"] == "Bash"
    })
    .await;
    pause(&f, task).await;
    assert_eq!(org(&f, task).await.status, "pausing", "the lead's process is still being stopped");
    let (o, _) =
        wait_org(&f, task, "the lead stopped", |o, _| o.interrupting == 0 && o.activity.kind == "idle").await;
    assert_eq!(o.status, "paused");
    assert!(o.question.is_none(), "the interrupted turn decided nothing");
    // The lead's process is gone well before its 20 s command would have ended.
    let exited = events(&f, "agent.exited").await;
    assert_eq!(exited.len(), 1, "{exited:?}");
    f.core.restart().await;
    let (client, _rx) = f.core.connect().await;
    f.client = client;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let o = org(&f, task).await;
    assert_eq!(o.status, "paused", "a restart keeps the pause: {:?}", o.reason);
    assert_eq!(supervision_prompts(task).len(), 1, "nothing started after the restart");
    resume(&f, task).await;
    let (o, _) = wait_org(&f, task, "the lead asked again", |o, _| o.question.is_some()).await;
    assert!(
        o.question.as_deref().unwrap().contains("Which language?"),
        "the next step, not the interrupted one"
    );
}

/// Pausing a team that is waiting (for a provider's reset) keeps it paused:
/// the timed wait no longer resumes it, and pausing twice is harmless.
#[tokio::test]
async fn a_waiting_team_can_be_paused_and_pausing_twice_changes_nothing() {
    let f = fixture().await;
    let lead = json!({ "supervise": [
        { "api_error": { "error": "rate_limit", "status": 429, "text": "limit", "resets_in_ms": 1500 } },
        directive(json!({ "summary": "Escalate", "escalate": { "to": "user", "question": "Go on?" } })),
    ]});
    let task = create_task(&f, format!("Wait then pause. {}", script(&lead))).await;
    // Only the fake Claude plays API errors.
    start_led_by(&f, task, "claude_code").await;
    wait_org(&f, task, "the wait for the reset", |o, _| o.status == "waiting").await;
    pause(&f, task).await;
    pause(&f, task).await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let o = org(&f, task).await;
    assert_eq!(o.status, "paused", "the reset passed but the pause holds: {:?}", o.reason);
    assert_eq!(events(&f, "workflow.paused").await.len(), 1, "one pause, journaled once");
    resume(&f, task).await;
    wait_org(&f, task, "the lead's question", |o, _| o.question.is_some()).await;
}

/// ADR 0058 (A3), the plan-doc case: a member whose task depends on an
/// investigation gets that investigation's structured report (findings with
/// evidence, tests, questions, blockers), the files its session opened with
/// the lines read, its report file and the assignment it came from, and is
/// told to build on that evidence, instead of a 2,000-character summary.
#[tokio::test]
async fn a_dependent_member_gets_the_dependencys_structured_report_and_files() {
    let f = fixture().await;
    no_review_required(&f).await;
    let diagnose = json!({ "investigate": [{
        "tools": [format!("tool:Read|{}", json!({ "file_path": "$CWD/README.md", "offset": 1, "limit": 40 }))],
        "report": audit_report() }] });
    let plan = json!({ "investigate": [{ "report": { "type": "findings", "summary": "Planned." } }] });
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "Diagnose, then plan", "agents": [
            { "key": "analyst", "title": "Analyst", "kind": "specialist", "responsibility": "r", "scope": ["src"], "provider": "claude_code" },
            { "key": "planner", "title": "Planner", "kind": "specialist", "responsibility": "r", "scope": ["docs"], "provider": "claude_code" }],
            "tasks": [
                { "key": "diagnose", "title": "Diagnose", "work": "investigation", "owner": "analyst", "scope": ["src"],
                  "description": format!("Find the cause; change nothing. {}", script(&diagnose)) },
                { "key": "plan", "title": "Plan the fix", "work": "investigation", "owner": "planner", "scope": ["docs"],
                  "depends_on": ["diagnose"], "description": format!("Plan from the diagnosis. {}", script(&plan)) }] })),
        directive(json!({ "summary": "Diagnosis assessed.", "assessments": [{ "task": "diagnose", "verdict": "accept" }] })),
        directive(json!({ "summary": "Plan assessed.", "assessments": [{ "task": "plan", "verdict": "accept" }],
            "escalate": { "to": "user", "question": "Next?" } })),
    ]});
    let task = create_task(&f, format!("Diagnose and plan. {}", script(&lead))).await;
    start_led_by(&f, task, "claude_code").await;
    let (o, _) = wait_org(&f, task, "the lead's question", |o, _| o.question.is_some()).await;
    let id = |key: &str| o.tasks.iter().find(|t| t.key == key).unwrap().task_id.unwrap();
    let dir = std::env::temp_dir().join("switchyard-fake-report");
    let prompt = std::fs::read_to_string(dir.join(format!("{}-investigate-0.prompt", id("plan")))).unwrap();
    let diagnose_assignment = detail(&f, id("diagnose")).await.assignments[0].id;
    // The structured report, whole (it fits), as a claim.
    for part in [
        "\"report\": {",
        "\"title\": \"Wrong order\"",
        "\"evidence\": \"the test fails with",
        "\"tests_run\"",
        "Is exit 3 intended?",
        "corpus/ is missing",
    ] {
        assert!(prompt.contains(part), "the hand-off has {part}: {prompt}");
    }
    assert!(!prompt.contains("\"report_shortened\""), "it fit whole");
    assert!(!prompt.contains("\"result_summary\""), "the summary is not given twice");
    // Core's facts: the files the session opened with the lines read, the report file, the assignment.
    assert!(prompt.contains("\"README.md:1-40\""), "{prompt}");
    assert!(prompt.contains(&format!("\"assignment_id\": \"{diagnose_assignment}\"")));
    assert!(prompt.contains("\"report_file\": \".switchyard/report-diagnose.md\""), "{prompt}");
    assert!(prompt.contains("Build on this evidence"));
    assert!(prompt.contains(&format!("SWITCHYARD TASK CONTEXT v{}", switchyard_tasks::CONTEXT_VERSION)));
    // ADR 0063: the shared context in full is in the workspace, and the context names it.
    assert!(prompt.contains("\"context_file\": \".switchyard/context.md\""), "{prompt}");
    let ws = f
        .client
        .call::<switchyard_protocol::methods::WorkspacesGet>(
            switchyard_protocol::methods::WorkspaceIdParams { workspace_id: o.workspace_id },
        )
        .await
        .unwrap()
        .workspace;
    let shared =
        std::fs::read_to_string(std::path::Path::new(&ws.path).join(".switchyard/context.md")).unwrap();
    assert!(
        shared.starts_with("<!-- Written by Switchyard") && shared.contains("Diagnose and plan"),
        "{shared}"
    );
    // The task without dependencies gets none of it.
    let first =
        std::fs::read_to_string(dir.join(format!("{}-investigate-0.prompt", id("diagnose")))).unwrap();
    assert!(!first.contains("Build on this evidence") && !first.contains("\"report\": {"));
}

/// ADR 0058 (A4): in auto mode a team investigation cannot validate silently:
/// its `cargo test` waits for the user (with the reason), reading still runs,
/// and the user's approval is the explicit authorization that runs it.
#[tokio::test]
async fn an_investigation_asks_before_running_tests_and_runs_them_once_approved() {
    use switchyard_protocol::methods::{
        ApprovalDecision, ApprovalsDecide, ApprovalsDecideParams, ApprovalsList, ApprovalsListParams,
    };
    let f = fixture().await;
    let task = analyst_team(
        &f,
        vec![
            format!("tool:Bash|{}", json!({ "command": "rg -n panic src" })),
            format!("tool:Bash|{}", json!({ "command": "cargo test -p scan" })),
        ],
    )
    .await;
    let asked =
        wait_event(&f, "the question about cargo test", |e| e["type"] == "agent.permission_requested").await;
    assert_eq!(asked["payload"]["input"]["command"], "cargo test -p scan");
    assert!(asked["payload"]["explanation"].as_str().unwrap().contains("investigation"), "{asked}");
    // The search before it ran without asking (auto mode).
    let started: Vec<Value> = events(&f, "agent.tool_started").await;
    assert!(started.iter().any(|e| e["payload"]["input"]["command"] == "rg -n panic src"));
    let pending = f
        .client
        .call::<ApprovalsList>(ApprovalsListParams {
            status: Some(switchyard_protocol::model::ApprovalStatus::Pending),
            ..Default::default()
        })
        .await
        .unwrap()
        .approvals;
    assert_eq!(pending.len(), 1);
    f.client
        .call::<ApprovalsDecide>(ApprovalsDecideParams {
            approval_id: pending[0].id,
            decision: ApprovalDecision::Approve,
            note: None,
        })
        .await
        .unwrap();
    wait_event(&f, "the approved test run", |e| {
        e["type"] == "agent.tool_completed" && e["payload"]["tool_use_id"] == "toolu_fake_2"
    })
    .await;
    wait_org(&f, task, "the lead's question", |o, _| o.question.is_some()).await;
}

// --- ADR 0058 acceptance fixes: every registered session, the delivery race, pausing ------

/// Every journaled event with its session (the `events` helper drops it).
async fn session_events(f: &Fixture, event_type: &str) -> Vec<(Option<Uuid>, Value)> {
    f.client
        .call::<EventsList>(EventsListParams { limit: Some(1000), ..Default::default() })
        .await
        .unwrap()
        .events
        .into_iter()
        .filter(|e| e.event_type == event_type)
        .map(|e| (e.context.session_id, e.payload))
        .collect()
}

/// The session that asked to run `command`, once it asked.
async fn asking_session(f: &Fixture, command: &str) -> Uuid {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        if let Some((Some(s), _)) = session_events(f, "agent.permission_requested")
            .await
            .into_iter()
            .find(|(_, p)| p["input"].to_string().contains(command))
        {
            return s;
        }
        if tokio::time::Instant::now() >= deadline {
            let all = f
                .client
                .call::<EventsList>(EventsListParams { limit: Some(1000), ..Default::default() })
                .await
                .unwrap()
                .events;
            let seen: Vec<String> = all
                .iter()
                .filter(|e| e.event_type.starts_with("agent.") && e.event_type != "agent.message")
                .map(|e| format!("{} {:?} {}", e.event_type, e.context.session_id, e.payload))
                .collect();
            panic!("timed out waiting for a request to run {command}: {seen:#?}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// What a halted side session shows: its pending request was cancelled and
/// denied by the pause, its next request was denied without evaluation, and
/// its process is gone; the team ends fully paused.
async fn assert_side_session_halted(f: &Fixture, task: Uuid, side: Uuid) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let denied = session_events(f, "agent.warning").await.into_iter().any(|(s, p)| {
            s == Some(side) && p["message"].as_str().is_some_and(|m| m.contains("without evaluation"))
        });
        if denied {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "the side session's next request was not denied");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let resolved = session_events(f, "agent.permission_resolved").await;
    assert!(
        resolved.iter().any(|(s, p)| *s == Some(side) && p["status"] == "cancelled"),
        "the pause cancelled the side session's pending request: {resolved:?}"
    );
    assert!(
        !resolved.iter().any(|(s, p)| *s == Some(side) && p["status"] == "approved"),
        "nothing of the side session was approved: {resolved:?}"
    );
    let (o, _) = wait_org(f, task, "fully paused", |o, _| o.status == "paused" && o.interrupting == 0).await;
    assert_eq!(o.status, "paused");
    let exited = session_events(f, "agent.exited").await;
    assert!(exited.iter().any(|(s, _)| *s == Some(side)), "the side session's process is gone");
    wait_event(f, "fully paused, journaled", |e| e["type"] == "organization.pause_completed").await;
    assert_eq!(events(f, "organization.pause_completed").await.len(), 1);
}

/// Pause halts a goal check that is running for the team (a side session the
/// gate registered): before this fix its gate snapshot was discarded, so the
/// check ran on and its requests were evaluated as usual.
#[tokio::test]
async fn pause_halts_a_running_goal_check() {
    let f = fixture_with(|c| c.watchdog_interval = Duration::from_millis(100)).await;
    let worker = json!({ "implement": [{ "tool": "write:src/greet.txt", "report": implementation("Greeting", &["src/greet.txt"]) }] });
    let verdict = json!({ "verdict": "drifting", "summary": "Never seen.", "criteria": [], "off_goal": [] });
    let lead = json!({
        "supervise": [
            directive(json!({ "summary": "One specialist", "agents": [
                { "key": "impl", "title": "Implementer", "kind": "specialist", "responsibility": "r", "scope": ["src"], "provider": "claude_code" }],
                "tasks": [{ "key": "code", "title": "Code", "work": "implementation", "owner": "impl",
                    "description": format!("Do it. {}", script(&worker)) }] })),
            directive(json!({ "summary": "ok", "assessments": [{ "task": "code", "verdict": "accept" }] })),
            // The lead's next turn waits on an approval: the team runs while the check runs.
            { "tool": "cmd:echo hold", "text": "```switchyard-org\n{\"summary\": \"Finished. Outstanding: none.\", \"done\": true}\n```" },
        ],
        // The referee (the fake Gemini here) asks to run a command (a review session: it asks), then another.
        "goal": { "tools": [
            "cmd:echo goal-first",
            "cmd:echo goal-after-pause",
        ], "text": format!("Checked.\n\n```switchyard-goal\n{verdict}\n```") },
    });
    let task = create_task(&f, format!("Greet. {}", script(&lead))).await;
    start(&f, task).await;
    let side = asking_session(&f, "echo goal-first").await;
    pause(&f, task).await;
    assert_side_session_halted(&f, task, side).await;
    assert!(events(&f, "organization.goal_checked").await.is_empty(), "the halted check decided nothing");
    assert!(
        !session_events(&f, "agent.permission_requested")
            .await
            .iter()
            .any(|(_, p)| p["input"].to_string().contains("echo goal-after-pause")),
        "the request after the pause was never evaluated"
    );
}

/// Pause halts a diagnosis that is running for the team (a side session).
#[tokio::test]
async fn pause_halts_a_running_diagnosis() {
    let f = fixture_with(|c| {
        c.watchdog_interval = Duration::from_millis(100);
        c.watchdog_limits.diagnose_after_ms = 0;
    })
    .await;
    one_agent_allowed(&f).await;
    no_review_required(&f).await;
    let d = json!({ "cause": "agent", "summary": "Never seen.", "evidence": [], "remedy": "resume" });
    let mut lead =
        refused_lead(&d, vec![directive(json!({ "summary": "Nothing is needed.", "done": true }))]);
    lead["diagnose"]["tools"] = json!(["cmd:echo diagnosis-first", "cmd:echo diagnosis-after-pause",]);
    let task = create_task(&f, format!("Small change. {}", script(&lead))).await;
    start(&f, task).await;
    let side = asking_session(&f, "echo diagnosis-first").await;
    let o = org(&f, task).await;
    assert!(o.question.is_none(), "a team waiting without a question can be paused: {o:?}");
    pause(&f, task).await;
    assert_side_session_halted(&f, task, side).await;
    assert!(events(&f, "task.diagnosed").await.is_empty(), "the halted diagnosis decided nothing");
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(org(&f, task).await.status, "paused", "no remedy resumed the paused team");
}

/// The delivery race (ADR 0058): a permission request was evaluated and
/// allowed, then the pause marked the session stopping, then the allow was
/// about to be delivered. It is never delivered as an allow: the tool never
/// runs.
#[tokio::test]
async fn an_allow_evaluated_before_a_pause_is_not_delivered_after_it() {
    let f = fixture_with(|c| {
        c.permission_delivery_test_pause = Duration::from_millis(1500);
        // The member's process stays (stopping, still attached) while the allow is delivered.
        c.agent_stop_grace = Duration::from_secs(10);
    })
    .await;
    no_review_required(&f).await;
    f.client
        .call::<PoliciesSetAutoMode>(PoliciesSetAutoModeParams {
            project_id: f.project_id,
            enabled: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    let analyst = json!({
        "investigate": [{ "tools": [format!("tool:Write|{}", json!({ "file_path": "$CWD/src/raced.txt" }))],
            "report": audit_report() }],
        "linger_ms": 5000,
    });
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One analyst", "agents": [
            { "key": "analyst", "title": "Analyst", "kind": "specialist", "responsibility": "r", "scope": ["src"],
              "provider": "claude_code" }],
            "tasks": [{ "key": "audit", "title": "Audit", "work": "investigation", "owner": "analyst", "scope": ["src"],
                "description": format!("Audit. {}", script(&analyst)) }] })),
        directive(json!({ "summary": "Assessed.", "escalate": { "to": "user", "question": "Next?" } })),
    ]});
    let task = create_task(&f, format!("Race. {}", script(&lead))).await;
    start(&f, task).await;
    // 1. The request was evaluated: an allow is committed (in-scope write, auto mode).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let session = loop {
        let allowed = f
            .client
            .call::<switchyard_protocol::methods::PoliciesEvaluations>(
                switchyard_protocol::methods::PoliciesEvaluationsParams {
                    project_id: Some(f.project_id),
                    decision: Some(PolicyDecision::Allow),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .evaluations
            .into_iter()
            .find(|e| e.tool_name == "Write");
        if let Some(e) = allowed {
            break e.session_id;
        }
        assert!(tokio::time::Instant::now() < deadline, "the write was not evaluated");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    // 2. The pause marks the session stopping while that allow waits to be delivered.
    pause(&f, task).await;
    let o = org(&f, task).await;
    assert_eq!(o.status, "pausing", "the session is stopping, its process still attached");
    // 3. The delivery comes after the acknowledgement, to a session marked stopping: withheld.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let warning = loop {
        let found = session_events(&f, "agent.warning").await.into_iter().find(|(s, p)| {
            *s == Some(session) && p["message"].as_str().is_some_and(|m| m.starts_with("Withheld the allow"))
        });
        if let Some((_, p)) = found {
            break p["message"].as_str().unwrap().to_owned();
        }
        assert!(tokio::time::Instant::now() < deadline, "the allow's delivery was not settled");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let (o, _) = wait_org(&f, task, "fully paused", |o, _| o.status == "paused" && o.interrupting == 0).await;
    assert!(!workspace_of(&f, &o).join("src/raced.txt").exists(), "the tool never ran: {warning}");
}

/// Pausing versus paused (ADR 0058): the acknowledgement comes while the
/// member's process is still being stopped, and every view says `pausing`;
/// Resume is refused until it is gone; then the team is `paused`, which is
/// journaled once, and Resume works. A restart while pausing leaves the team
/// paused (the processes ended with the old Core).
#[tokio::test]
async fn a_pause_is_pausing_until_its_processes_exit_and_survives_a_restart() {
    let mut f = fixture().await;
    let task = analyst_team(&f, vec![format!("tool:Bash|{}", json!({ "command": "sleep 20000" }))]).await;
    wait_event(&f, "the member's command", |e| {
        e["type"] == "agent.tool_started" && e["payload"]["tool_name"] == "Bash"
    })
    .await;
    pause(&f, task).await;
    // The member's process runs a blocking command: interrupt, a 3 s wait, then the stop's grace.
    let o = org(&f, task).await;
    assert_eq!((o.status.as_str(), o.interrupting), ("pausing", 1), "acknowledged while still stopping");
    let w = f
        .client
        .call::<switchyard_protocol::methods::WorkflowsGet>(TaskIdParams { task_id: task })
        .await
        .unwrap()
        .workflow
        .unwrap();
    assert_eq!(w.status, "pausing", "workflows.get agrees");
    assert_eq!(detail(&f, task).await.workflow.unwrap().status, "pausing", "tasks.get agrees");
    let refused = f
        .client
        .call::<switchyard_protocol::methods::WorkflowsResume>(TaskIdParams { task_id: task })
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("still pausing"), "{refused}");
    assert!(events(&f, "organization.pause_completed").await.is_empty(), "not fully paused yet");
    let (o, d) = wait_org(&f, task, "fully paused", |o, _| o.status == "paused").await;
    assert_eq!(o.interrupting, 0);
    assert_eq!(d.workflow.unwrap().status, "paused");
    wait_event(&f, "fully paused, journaled", |e| e["type"] == "organization.pause_completed").await;
    assert_eq!(events(&f, "organization.pause_completed").await.len(), 1);

    // A second team paused while pausing, then Core restarts.
    let task2 = {
        let analyst = json!({ "investigate": [{ "tools": [format!("tool:Bash|{}", json!({ "command": "sleep 20000" }))], "report": audit_report() }] });
        let lead = json!({ "supervise": [
            directive(json!({ "summary": "One analyst", "agents": [
                { "key": "analyst", "title": "Analyst", "kind": "specialist", "responsibility": "r", "scope": ["src"],
                  "provider": "claude_code" }],
                "tasks": [{ "key": "audit", "title": "Audit", "work": "investigation", "owner": "analyst", "scope": ["src"],
                    "description": format!("Audit again; change nothing. {}", script(&analyst)) }] })),
            directive(json!({ "summary": "Assessed.", "escalate": { "to": "user", "question": "Next?" } })),
        ]});
        let t = create_task(&f, format!("Audit two. {}", script(&lead))).await;
        start(&f, t).await;
        t
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while session_events(&f, "agent.tool_started")
        .await
        .iter()
        .filter(|(_, p)| p["tool_name"] == "Bash")
        .count()
        < 2
    {
        assert!(tokio::time::Instant::now() < deadline, "the second member's command did not start");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    pause(&f, task2).await;
    assert_eq!(org(&f, task2).await.status, "pausing");
    f.core.restart().await;
    let (client, _rx) = f.core.connect().await;
    f.client = client;
    let o = org(&f, task2).await;
    assert_eq!((o.status.as_str(), o.interrupting), ("paused", 0), "the old Core's processes are gone");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(org(&f, task2).await.status, "paused", "the restart keeps the pause");
    resume(&f, task).await;
    resume(&f, task2).await;
    wait_org(&f, task2, "the lead decides after the restart", |o, _| o.status != "paused").await;
}

/// ADR 0063: a member's first implementation turn in which Core recorded no file
/// change and no command goes back to the member once, without a lead turn; its
/// next turn does the work and reaches the lead as usual.
#[tokio::test]
async fn a_first_turn_that_only_planned_goes_back_to_the_member() {
    let f = fixture().await;
    let coder = json!({ "implement": [
        { "report": implementation("I will create src/greet.txt next", &[]) },
        { "tool": "write:src/greet.txt", "report": implementation("Created src/greet.txt", &["src/greet.txt"]) },
    ]});
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One implementer.",
            "agents": [{ "key": "impl", "title": "Implementer", "kind": "specialist", "responsibility": "Code",
                "scope": ["src"], "capabilities": ["coding"], "provider": "claude_code" }],
            "tasks": [{ "key": "code", "title": "Write it", "work": "implementation", "owner": "impl", "scope": ["src"],
                "description": format!("Create src/greet.txt. {}", script(&coder)), "acceptance": ["It greets"] }] })),
        directive(json!({ "summary": "Stop here.", "escalate": { "to": "user", "question": "Stop?" } })),
    ]});
    let task = create_task(&f, format!("Small change. {}", script(&lead))).await;
    start_led_by(&f, task, "claude_code").await;
    let (o, _) = wait_org(&f, task, "the lead's question", |o, _| o.question.is_some()).await;
    assert_eq!(o.usage.supervision_turns, 2, "the plan, then the real report: no turn for the plan-only one");
    let code = o.tasks.iter().find(|t| t.key == "code").unwrap();
    assert_eq!(detail(&f, code.task_id.unwrap()).await.assignments.len(), 2);
    assert!(o.context.iter().any(|c| c.text.contains("sent the task back to it once")), "{:?}", o.context);
    let dir = std::env::temp_dir().join("switchyard-fake-report");
    let second =
        std::fs::read_to_string(dir.join(format!("{}-implement-1.prompt", code.task_id.unwrap()))).unwrap();
    assert!(second.contains("Do the work now"), "{second}");
    assert!(f.repo.exists());
}

/// ADR 0063: a new team in a project reads what the earlier, ended teams
/// decided and found: Core writes it to `.switchyard/knowledge.md` before every
/// turn and names it in the member's context.
#[tokio::test]
async fn a_new_team_gets_what_earlier_teams_in_the_project_decided() {
    let f = fixture().await;
    no_review_required(&f).await;
    let team = |marker: &str, decision: &str| {
        let coder = json!({ "implement": [
            { "tool": "write:src/greet.txt", "report": implementation("Wrote it", &["src/greet.txt"]) } ]});
        let lead = json!({ "supervise": [
            directive(json!({ "summary": "One implementer.",
                "agents": [{ "key": "impl", "title": "Implementer", "kind": "specialist", "responsibility": "Code",
                    "scope": ["src"], "capabilities": ["coding"], "provider": "claude_code" }],
                "tasks": [{ "key": "code", "title": "Write it", "work": "implementation", "owner": "impl", "scope": ["src"],
                    "description": format!("{marker}. {}", script(&coder)), "acceptance": ["It greets"] }],
                "context": [{ "kind": "decision", "status": "decided", "text": decision }] })),
            directive(json!({ "summary": "ok", "assessments": [{ "task": "code", "verdict": "accept" }] })),
            directive(json!({ "summary": "Finished. Outstanding: none.", "done": true })),
        ]});
        format!("{marker}. {}", script(&lead))
    };
    let first = create_task(&f, team("First", "GREETINGS-LIVE-IN-SRC-GREET")).await;
    start_led_by(&f, first, "claude_code").await;
    wait_org(&f, first, "the first team's end", |o, _| o.status == "done").await;

    let second = create_task(&f, team("Second", "Another decision")).await;
    start_led_by(&f, second, "claude_code").await;
    let (o, _) = wait_org(&f, second, "the second team's end", |o, _| o.status == "done").await;
    let code = o.tasks.iter().find(|t| t.key == "code").unwrap().task_id.unwrap();
    let dir = std::env::temp_dir().join("switchyard-fake-report");
    let prompt = std::fs::read_to_string(dir.join(format!("{code}-implement-0.prompt"))).unwrap();
    assert!(prompt.contains("\"knowledge_file\": \".switchyard/knowledge.md\""), "{prompt}");
    let ws = f
        .client
        .call::<switchyard_protocol::methods::WorkspacesGet>(
            switchyard_protocol::methods::WorkspaceIdParams { workspace_id: o.workspace_id },
        )
        .await
        .unwrap()
        .workspace;
    let knowledge =
        std::fs::read_to_string(std::path::Path::new(&ws.path).join(".switchyard/knowledge.md")).unwrap();
    assert!(knowledge.contains("GREETINGS-LIVE-IN-SRC-GREET"), "{knowledge}");
    assert!(!knowledge.contains("Another decision"), "only ended teams: {knowledge}");
}

/// 2026-12-08 benchmark: a test run's `__pycache__/` outside the member's scope
/// cost a correction turn. Out-of-scope files are judged from Git's view of the
/// workspace: a file the project's ignore rules ignore is not a change of the
/// task (here `__pycache__/`), while an untracked file no rule ignores is.
#[tokio::test]
async fn ignored_generated_files_are_not_outside_the_scope() {
    let f = fixture().await;
    no_review_required(&f).await;
    std::fs::write(f.repo.join(".gitignore"), "__pycache__/\n").unwrap();
    common::run_git(&f.repo, &["add", ".gitignore"]);
    common::run_git(&f.repo, &["commit", "-q", "-m", "ignore bytecode"]);
    let ws = f
        .client
        .call::<switchyard_protocol::methods::WorkspacesCreate>(
            switchyard_protocol::methods::WorkspacesCreateParams {
                project_id: f.project_id,
                name: None,
                base_ref: None,
            },
        )
        .await
        .unwrap()
        .workspace;
    // What a test run leaves behind, and a stray file no rule ignores.
    let path = std::path::Path::new(&ws.path);
    std::fs::create_dir_all(path.join("__pycache__")).unwrap();
    std::fs::write(path.join("__pycache__/greet.cpython-311.pyc"), "bytecode").unwrap();
    std::fs::write(path.join("notes.txt"), "stray\n").unwrap();

    let coder = json!({ "implement": [
        { "tool": "write:src/greet.txt", "report": implementation("Wrote it", &["src/greet.txt"]) } ]});
    let lead = json!({ "supervise": [
        directive(json!({ "summary": "One implementer.",
            "agents": [{ "key": "impl", "title": "Implementer", "kind": "specialist", "responsibility": "Code",
                "scope": ["src"], "capabilities": ["coding"], "provider": "claude_code" }],
            "tasks": [{ "key": "code", "title": "Write it", "work": "implementation", "owner": "impl", "scope": ["src"],
                "description": format!("Create src/greet.txt. {}", script(&coder)), "acceptance": ["It greets"] }] })),
        directive(json!({ "summary": "Stop here.", "escalate": { "to": "user", "question": "Stop?" } })),
    ]});
    let task = create_task(&f, format!("Small change. {}", script(&lead))).await;
    f.client
        .call::<WorkflowsStart>(WorkflowsStartParams {
            task_id: task,
            overrides: Default::default(),
            workspace_id: Some(ws.id),
            definition: Some("organization".into()),
            lead: Some(RoleBinding { provider: "claude_code".into(), model: None }),
        })
        .await
        .unwrap();
    let (o, _) = wait_org(&f, task, "the lead's question", |o, _| o.question.is_some()).await;
    let outside: Vec<&str> =
        o.context.iter().filter(|c| c.text.contains("outside its scope")).map(|c| c.text.as_str()).collect();
    assert_eq!(outside.len(), 1, "{:?}", o.context);
    assert!(outside[0].contains("notes.txt"), "a file no rule ignores still counts: {}", outside[0]);
    assert!(!outside[0].contains("__pycache__"), "an ignored file is not a change: {}", outside[0]);
    let progress: Vec<&str> = o
        .context
        .iter()
        .filter(|c| c.text.starts_with("Files changed in the workspace"))
        .map(|c| c.text.as_str())
        .collect();
    assert!(progress.iter().all(|t| !t.contains("__pycache__")), "{progress:?}");
}
