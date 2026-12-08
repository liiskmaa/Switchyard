use std::collections::BTreeMap;

use super::*;

const T0: i64 = 1_000_000;

fn lead() -> Agent {
    Agent {
        id: Uuid::now_v7(),
        key: LEAD.into(),
        title: "Engineering lead".into(),
        kind: AgentKind::Supervisor,
        reports_to: None,
        responsibility: "Deliver the objective".into(),
        scope: vec![],
        capabilities: vec!["reasoning".into()],
        provider: "codex".into(),
        model: None,
        selection: "chosen by the user".into(),
        status: AgentStatus::Idle,
        created_by: "user".into(),
        depth: 1,
    }
}

fn objective() -> OrgTask {
    OrgTask {
        key: ROOT.into(),
        task_id: Some(Uuid::now_v7()),
        title: "Greet users in their language".into(),
        description: Some("Add a greeting".into()),
        work: WorkKind::Coordination,
        parent: None,
        owner: LEAD.into(),
        scope: vec![],
        acceptance: vec!["Greets in Estonian".into()],
        depends_on: vec![],
        state: TaskState::Planning,
        corrections: 0,
        attempts: 0,
        turns: 0,
        retries: 0,
        late: false,
        instructions: vec![],
        current_instructions: vec![],
        refs: vec![],
        auto_accept: false,
        sent_back: false,
        summary: None,
        created_by: "user".into(),
        last_turn: None,
    }
}

fn empty() -> OrgState {
    OrgState {
        status: OrgStatus::Running,
        reason: None,
        limits: Limits::default(),
        agents: vec![],
        tasks: vec![],
        queue: vec![],
        activity: Activity::Idle,
        repairs: 0,
        supervision_turns: 0,
        started_at_ms: 0,
        cost_usd: 0.0,
        tokens: 0,
        usage: Default::default(),
        budget_revision: 0,
        budget_warned: None,
        supervisor_sessions: Default::default(),
        question_from: None,
        open_question: None,
        final_summary: None,
        sessions: BTreeMap::new(),
        turn_after_seq: 0,
        supervising_session: None,
        dead_ends_reported: vec![],
        scope_agreed: false,
        turns_since_progress: 0,
        supervision_turns_granted: 0,
        goal: None,
        goal_due: false,
        last_goal_check_ms: 0,
        supervision_failures: 0,
        unavailable: Default::default(),
        resume_at_ms: None,
        auto_resumes: 0,
        interventions: vec![],
        intervention_seq: 0,
    }
}

fn started() -> OrgState {
    let d = decide(
        &empty(),
        &Input::Start { objective: Box::new(objective()), lead: Box::new(lead()), now_ms: T0 },
    )
    .unwrap();
    assert!(
        matches!(&d.action, Action::Supervise { checkpoint } if checkpoint.supervisor == LEAD && checkpoint.items == vec![CheckpointItem::Plan])
    );
    assert!(
        d.context.iter().any(|c| c.kind == ContextKind::Objective && c.status == ContextStatus::Verified)
    );
    d.state
}

fn directive(json: &str) -> Directive {
    parse_directive(&format!("```switchyard-org\n{json}\n```")).unwrap()
}

/// Supervises with Core's usual answers: every requested agent gets `codex`.
fn supervise(state: &OrgState, agent: &str, json: &str) -> Decision {
    let dir = directive(json);
    let mut selections = BTreeMap::new();
    let mut ids = BTreeMap::new();
    for a in &dir.agents {
        selections.insert(
            a.key.clone(),
            Ok(Selected { provider: "claude_code".into(), model: None, rationale: "test".into() }),
        );
        ids.insert(format!("agent:{}", a.key), Uuid::now_v7());
    }
    for t in &dir.tasks {
        ids.insert(format!("task:{}", t.key), Uuid::now_v7());
    }
    decide(
        state,
        &Input::Supervised {
            agent: agent.into(),
            directive: Ok(dir),
            block: None,
            selections,
            new_ids: ids,
            now_ms: T0 + 1,
        },
    )
    .unwrap()
}

fn worked(state: &OrgState, task: &str, outcome: WorkerOutcome, evidence: Evidence) -> Decision {
    decide(
        state,
        &Input::Worked { task: task.into(), outcome, evidence, report_incomplete: false, now_ms: T0 + 2 },
    )
    .unwrap()
}

const PLAN: &str = r#"{"summary": "One implementer is enough",
  "agents": [{"key": "impl", "title": "Implementation specialist", "kind": "specialist",
    "responsibility": "Implement the greeting", "scope": ["src"], "capabilities": ["coding"]}],
  "tasks": [{"key": "greet", "title": "Implement the greeting", "work": "implementation", "owner": "impl",
    "acceptance": ["Greets in Estonian"]}]}"#;

fn delivered(s: &str) -> WorkerOutcome {
    WorkerOutcome::Delivered { summary: s.into() }
}

#[test]
fn a_plan_creates_agents_and_tasks_and_starts_the_first_work() {
    let d = supervise(&started(), LEAD, PLAN);
    assert_eq!(d.created_tasks, vec!["greet"]);
    let impl_agent = d.state.agent("impl").unwrap();
    assert_eq!((impl_agent.depth, impl_agent.reports_to.as_deref()), (2, Some(LEAD)));
    let greet = d.state.task("greet").unwrap();
    assert_eq!(greet.scope, vec!["src"], "work inherits its owner's scope");
    assert!(greet.task_id.is_some(), "Core pre-allocates the M6 task id");
    assert_eq!(d.state.task(ROOT).unwrap().state, TaskState::Delegated);
    assert_eq!(d.action, Action::Work { task: "greet".into(), agent: "impl".into(), instructions: vec![] });
    assert!(matches!(d.state.activity, Activity::Working { ref task, .. } if task == "greet"));
    assert_eq!(d.state.supervision_turns, 1);
}

#[test]
fn the_supervisor_reviews_verified_evidence_and_corrects_scope_drift() {
    let s = supervise(&started(), LEAD, PLAN).state;
    let evidence = Evidence {
        changed_files: vec!["src/greet.txt".into(), "scratch.txt".into()],
        outside_scope: vec!["scratch.txt".into()],
        checks: None,
    };
    let d = worked(&s, "greet", delivered("Added the greeting"), evidence);
    // The verified observation goes into the shared context and the checkpoint.
    assert!(d.context.iter().any(|c| c.kind == ContextKind::Observation
        && c.status == ContextStatus::Verified
        && c.text.contains("scratch.txt")));
    let Action::Supervise { checkpoint } = &d.action else { panic!("{:?}", d.action) };
    assert_eq!(checkpoint.supervisor, LEAD);
    assert!(
        matches!(&checkpoint.items[0], CheckpointItem::Reported { evidence, .. } if evidence.outside_scope == vec!["scratch.txt"])
    );
    // Correction goes back to the same specialist with the instruction.
    let d = supervise(
        &d.state,
        LEAD,
        r#"{"summary": "Out of scope", "assessments": [{"task": "greet", "verdict": "correct",
            "instructions": "Delete scratch.txt; change only src/", "evidence": "Switchyard saw scratch.txt"}]}"#,
    );
    assert_eq!(
        d.action,
        Action::Work {
            task: "greet".into(),
            agent: "impl".into(),
            instructions: vec!["Delete scratch.txt; change only src/".into()]
        }
    );
    assert_eq!(d.state.task("greet").unwrap().corrections, 1);
    assert!(
        d.context.iter().any(|c| c.kind == ContextKind::Instruction && c.status == ContextStatus::Decided)
    );
    // The corrected work is accepted; then the lead sees everything finished and reports done.
    let d = worked(&d.state, "greet", delivered("Removed scratch.txt"), Evidence::default());
    let d = supervise(
        &d.state,
        LEAD,
        r#"{"summary": "Good", "assessments": [{"task": "greet", "verdict": "accept"}]}"#,
    );
    assert_eq!(d.closed_tasks, vec![("greet".to_owned(), true)], "{:?}", d.changes);
    let Action::Supervise { checkpoint } = &d.action else { panic!("{:?}", d.action) };
    assert_eq!(checkpoint.items, vec![CheckpointItem::ChildrenFinished]);
    let d = supervise(&d.state, LEAD, r#"{"summary": "Done. Outstanding: none.", "done": true}"#);
    assert_eq!(d.action, Action::Deliver { summary: "Done. Outstanding: none.".into() });
    assert_eq!(d.state.status, OrgStatus::Done);
    // Delivery can send it back to the lead.
    let back = decide(&d.state, &Input::Reopen { text: "validation failed".into(), now_ms: T0 + 9 }).unwrap();
    let Action::Supervise { checkpoint } = &back.action else { panic!("{:?}", back.action) };
    assert!(
        matches!(&checkpoint.items[0], CheckpointItem::Instruction { text, .. } if text == "validation failed")
    );
    // Inputs after the end change nothing.
    let after = worked(&d.state, "greet", delivered("late"), Evidence::default());
    assert_eq!(after.state, d.state);
}

#[test]
fn done_is_refused_while_work_is_open_and_the_directive_changes_nothing() {
    let s = supervise(&started(), LEAD, PLAN).state;
    let s = worked(&s, "greet", delivered("x"), Evidence::default()).state;
    let d = supervise(&s, LEAD, r#"{"summary": "All done", "done": true}"#);
    assert!(matches!(&d.changes[0], Change::DirectiveRejected { error, .. } if error.contains("still open")));
    let Action::Supervise { checkpoint } = &d.action else { panic!() };
    assert!(checkpoint.items.iter().any(|i| matches!(i, CheckpointItem::Rejected { .. })));
    assert_eq!(d.state.task("greet").unwrap().state, TaskState::Reported);
}

#[test]
fn limits_and_authority_are_enforced() {
    let s = started();
    let mut few = s.clone();
    few.limits.max_agents = 1;
    for (state, json, expect) in [
        (&few, PLAN, "its limit"),
        (
            &s,
            r#"{"summary": "x", "agents": [{"key": "a", "title": "A", "kind": "specialist", "responsibility": "r", "reports_to": "nobody"}]}"#,
            "not in the organization",
        ),
        (
            &s,
            r#"{"summary": "x", "tasks": [{"key": "t", "title": "T", "work": "implementation", "owner": "lead", "scope": ["src"]}]}"#,
            "specialist",
        ),
        (
            &s,
            r#"{"summary": "x", "agents": [{"key": "a", "title": "A", "kind": "specialist", "responsibility": "r"}],
              "tasks": [{"key": "t", "title": "T", "work": "implementation", "owner": "a"}]}"#,
            "needs a scope",
        ),
        (
            &s,
            r#"{"summary": "x", "agents": [{"key": "a", "title": "A", "kind": "specialist", "responsibility": "r", "scope": ["src"]}],
              "tasks": [{"key": "t", "title": "T", "work": "implementation", "owner": "a"},
                        {"key": "u", "title": " t ", "work": "implementation", "owner": "a"}]}"#,
            "already exists",
        ),
        (
            &s,
            r#"{"summary": "x", "agents": [{"key": "a", "title": "A", "kind": "specialist", "responsibility": "r", "scope": ["src"]}],
              "tasks": [{"key": "t", "title": "T", "work": "implementation", "owner": "a", "depends_on": ["zz"]}]}"#,
            "does not exist",
        ),
        (
            &s,
            r#"{"summary": "x", "agents": [{"key": "a", "title": "A", "kind": "specialist", "responsibility": "r", "scope": ["src"]},
                                          {"key": "b", "title": "B", "kind": "specialist", "responsibility": "r", "reports_to": "a"}]}"#,
            "not a supervisor",
        ),
        (&s, r#"{"summary": "Nothing"}"#, "a plan needs at least one task"),
    ] {
        let d = supervise(state, LEAD, json);
        let err = d.changes.iter().find_map(|c| match c {
            Change::DirectiveRejected { error, .. } => Some(error.clone()),
            _ => None,
        });
        assert!(err.as_deref().is_some_and(|e| e.contains(expect)), "{json}: {err:?}");
        assert!(
            d.state.agents.len() == state.agents.len() && d.state.tasks.len() == state.tasks.len(),
            "atomic: {json}"
        );
    }
    // Depth.
    let mut shallow = s.clone();
    shallow.limits.max_depth = 2;
    let d = supervise(
        &shallow,
        LEAD,
        r#"{"summary": "x", "agents": [{"key": "sub", "title": "Sub", "kind": "supervisor", "responsibility": "r"},
            {"key": "deep", "title": "Deep", "kind": "specialist", "responsibility": "r", "reports_to": "sub", "scope": ["a"]}]}"#,
    );
    assert!(
        d.changes
            .iter()
            .any(|c| matches!(c, Change::DirectiveRejected { error, .. } if error.contains("levels")))
    );
}

#[test]
fn corrections_are_bounded() {
    let mut s = supervise(&started(), LEAD, PLAN).state;
    s.limits.max_corrections = 1;
    let s = worked(&s, "greet", delivered("x"), Evidence::default()).state;
    let correct = r#"{"summary": "again", "assessments": [{"task": "greet", "verdict": "correct", "instructions": "fix it"}]}"#;
    let s = supervise(&s, LEAD, correct).state;
    let s = worked(&s, "greet", delivered("y"), Evidence::default()).state;
    let d = supervise(&s, LEAD, correct);
    assert!(d.changes.iter().any(
        |c| matches!(c, Change::DirectiveRejected { error, .. } if error.contains("correction rounds"))
    ));
}

#[test]
fn invalid_directives_are_retried_then_a_person_decides() {
    let mut s = started();
    for n in 1..=MAX_REPAIRS + 1 {
        let d = decide(
            &s,
            &Input::Supervised {
                agent: LEAD.into(),
                directive: Err("the turn ended without a switchyard-org block".into()),
                block: None,
                selections: BTreeMap::new(),
                new_ids: BTreeMap::new(),
                now_ms: T0,
            },
        )
        .unwrap();
        s = d.state;
        if n <= MAX_REPAIRS {
            assert!(matches!(d.action, Action::Supervise { .. }), "repair turn {n}");
        } else {
            assert_eq!(s.status, OrgStatus::Waiting);
            assert!(s.reason.as_deref().unwrap().contains("rejected"));
        }
    }
    // Resume asks the same supervisor again, with the error.
    let d = decide(&s, &Input::Resume { now_ms: T0 }).unwrap();
    let Action::Supervise { checkpoint } = d.action else { panic!() };
    assert!(checkpoint.items.iter().any(|i| matches!(i, CheckpointItem::Rejected { .. })));
}

#[test]
fn several_supervisors_report_through_the_hierarchy() {
    let s = supervise(
        &started(),
        LEAD,
        r#"{"summary": "Code and docs",
          "agents": [{"key": "impl", "title": "Implementer", "kind": "specialist", "responsibility": "code", "scope": ["src"]},
                     {"key": "docs-lead", "title": "Documentation supervisor", "kind": "supervisor", "responsibility": "docs", "scope": ["docs"]}],
          "tasks": [{"key": "code", "title": "Code", "work": "implementation", "owner": "impl"},
                    {"key": "docs", "title": "Document it", "work": "coordination", "owner": "docs-lead", "depends_on": ["code"]}]}"#,
    )
    .state;
    assert!(matches!(&d_action(&s), Some(t) if t == "code"));
    let s = worked(&s, "code", delivered("done"), Evidence::default()).state;
    let d =
        supervise(&s, LEAD, r#"{"summary": "ok", "assessments": [{"task": "code", "verdict": "accept"}]}"#);
    // The documentation supervisor now plans its own scope.
    let Action::Supervise { checkpoint } = &d.action else { panic!("{:?}", d.action) };
    assert_eq!((checkpoint.supervisor.as_str(), checkpoint.task.as_str()), ("docs-lead", "docs"));
    let d = supervise(
        &d.state,
        "docs-lead",
        r#"{"summary": "One writer", "agents": [{"key": "writer", "title": "API docs writer", "kind": "specialist", "responsibility": "write", "scope": ["docs"]}],
           "tasks": [{"key": "api-docs", "title": "API docs", "work": "documentation", "owner": "writer"}]}"#,
    );
    assert_eq!(d.state.agent("writer").unwrap().depth, 3);
    assert_eq!(d.state.reviewer_of("api-docs").as_deref(), Some("docs-lead"));
    // The lead cannot assess work in the docs supervisor's scope.
    let s = worked(&d.state, "api-docs", delivered("written"), Evidence::default()).state;
    let Activity::Supervising { checkpoint } = &s.activity else { panic!() };
    assert_eq!(checkpoint.supervisor, "docs-lead");
    let s = supervise(
        &s,
        "docs-lead",
        r#"{"summary": "fine", "assessments": [{"task": "api-docs", "verdict": "accept"}]}"#,
    )
    .state;
    // All its work is finished: it reports done; the lead reviews the coordination task.
    let d = supervise(&s, "docs-lead", r#"{"summary": "Docs complete", "done": true}"#);
    let Action::Supervise { checkpoint } = &d.action else { panic!("{:?}", d.action) };
    assert_eq!(checkpoint.supervisor, LEAD);
    assert!(matches!(&checkpoint.items[0], CheckpointItem::Reported { task, .. } if task == "docs"));
    let d = supervise(
        &d.state,
        LEAD,
        r#"{"summary": "ok", "assessments": [{"task": "docs", "verdict": "accept"}]}"#,
    );
    let d = supervise(&d.state, LEAD, r#"{"summary": "All done", "done": true}"#);
    assert!(matches!(d.action, Action::Deliver { .. }));
}

fn d_action(s: &OrgState) -> Option<String> {
    match &s.activity {
        Activity::Working { task, .. } => Some(task.clone()),
        _ => None,
    }
}

#[test]
fn an_observation_interrupts_the_turn_once_and_the_supervisor_decides() {
    let s = supervise(&started(), LEAD, PLAN).state;
    let obs = Input::Observed {
        task: "greet".into(),
        observation: Observation::OutsideScope { paths: vec!["README.md".into()] },
    };
    let d = decide(&s, &obs).unwrap();
    assert_eq!(d.action, Action::Interrupt { task: "greet".into(), intervention: None });
    assert!(d.context.iter().any(|c| c.kind == ContextKind::Observation && c.text.contains("README.md")));
    assert_eq!(decide(&d.state, &obs).unwrap().action, Action::None, "interrupted once");
    let d = worked(
        &d.state,
        "greet",
        WorkerOutcome::Interrupted { reason: "interrupted by Switchyard".into() },
        Evidence::default(),
    );
    let Action::Supervise { checkpoint } = &d.action else { panic!("{:?}", d.action) };
    assert!(checkpoint.items.iter().any(|i| matches!(i, CheckpointItem::Observed { .. })));
    assert!(checkpoint.items.iter().any(|i| matches!(i, CheckpointItem::Reported { .. })));
}

#[test]
fn failed_turns_are_retried_once_then_reviewed() {
    let s = supervise(&started(), LEAD, PLAN).state;
    let d = worked(&s, "greet", WorkerOutcome::Failed { reason: "no report".into() }, Evidence::default());
    let Action::Work { instructions, .. } = &d.action else { panic!("{:?}", d.action) };
    assert!(instructions[0].contains("no report"));
    let d = worked(&d.state, "greet", WorkerOutcome::Failed { reason: "again".into() }, Evidence::default());
    assert!(matches!(d.action, Action::Supervise { .. }));
}

#[test]
fn escalations_reach_the_user_and_the_answer_returns_to_the_supervisor() {
    let d = supervise(
        &started(),
        LEAD,
        r#"{"summary": "Unclear", "escalate": {"to": "user", "question": "Which languages?"}}"#,
    );
    assert_eq!(d.state.status, OrgStatus::Waiting);
    assert_eq!(d.state.question_from.as_deref(), Some(LEAD));
    assert!(decide(&d.state, &Input::Resume { now_ms: T0 }).is_err(), "an escalation needs an answer");
    let d = decide(&d.state, &Input::Answer { text: "Estonian and English".into(), now_ms: T0 }).unwrap();
    let Action::Supervise { checkpoint } = &d.action else { panic!() };
    // ADR 0059: the lead's next turn is a fresh session, so the answer carries its question.
    assert_eq!(
        checkpoint.items[0],
        CheckpointItem::Answer {
            text: "Estonian and English".into(),
            question: Some("Which languages?".into())
        }
    );
    assert_eq!(d.state.open_question, None, "answered once");
    let prompt = render_supervisor(&d.state, checkpoint, &[], &[], None, &[], &Default::default());
    assert!(
        prompt.contains("You asked the user: Which languages?\n  The user answered: Estonian and English"),
        "{prompt}"
    );
}

#[test]
fn stale_inputs_cancel_pause_and_limits() {
    let s = supervise(&started(), LEAD, PLAN).state;
    assert_eq!(worked(&s, "other", delivered("x"), Evidence::default()).state, s, "not the running task");
    let d = decide(&s, &Input::Pause).unwrap();
    let paused = worked(&d.state, "greet", delivered("x"), Evidence::default());
    assert_eq!(paused.action, Action::None, "nothing new starts while paused");
    assert_eq!(paused.state.queue.len(), 1, "the checkpoint waits");
    let d = decide(&paused.state, &Input::Resume { now_ms: T0 + 5 }).unwrap();
    assert!(matches!(d.action, Action::Supervise { .. }));
    let d = decide(&d.state, &Input::Cancel { reason: "no longer needed".into() }).unwrap();
    assert_eq!((d.state.status, d.action.clone()), (OrgStatus::Cancelled, Action::Stop));
    // Time limit.
    let mut s = started();
    s.activity = Activity::Idle;
    s.queue.clear();
    s.tasks[0].state = TaskState::Delegated;
    let d = decide(&s, &Input::Tick { now_ms: T0 + 241 * 60_000 }).unwrap();
    assert!(d.state.reason.as_deref().unwrap().contains("time limit"));
}

#[test]
fn scope_matching() {
    let scope = vec!["src/".to_owned(), "docs/api.md".to_owned()];
    assert!(in_scope("src/a.rs", &scope) && in_scope("./src/x/y", &scope) && in_scope("docs/api.md", &scope));
    assert!(
        !in_scope("srcx/a", &scope) && !in_scope("docs/other.md", &scope) && !in_scope("README.md", &scope)
    );
    assert!(in_scope("anything", &[".".to_owned()]));
}

#[test]
fn prompts_carry_scope_evidence_and_status_labels() {
    let s = supervise(&started(), LEAD, PLAN).state;
    let d = worked(
        &s,
        "greet",
        delivered("Added"),
        Evidence { changed_files: vec!["x".into()], outside_scope: vec!["x".into()], checks: None },
    );
    let Action::Supervise { checkpoint } = &d.action else { panic!() };
    let entries: Vec<ContextEntry> = d
        .context
        .iter()
        .enumerate()
        .map(|(i, c)| ContextEntry {
            seq: i as i64 + 1,
            kind: c.kind,
            status: c.status,
            text: c.text.clone(),
            task: c.task.clone(),
            source: c.source.clone(),
            supersedes: None,
        })
        .collect();
    let p = render_supervisor(
        &d.state,
        checkpoint,
        &entries,
        &["codex: gpt-6-luna".into()],
        None,
        &[],
        &Default::default(),
    );
    assert!(p.contains("\"role\": \"supervise\"") && p.contains("OUTSIDE the task's scope: x"));
    assert!(p.contains("(verified, from core)") && p.contains("```switchyard-org"));
    assert!(p.contains("one session at a time"));
    let b = worker_brief(&d.state, "greet", &entries, &["do it".into()]).unwrap();
    assert_eq!(b.scope, vec!["src"]);
    assert!(b.supervisor.contains("Engineering lead"));
    let superseding = ContextEntry { seq: 99, supersedes: Some(1), ..entries[0].clone() };
    let all = [entries.clone(), vec![superseding]].concat();
    assert_eq!(current(&all)[0].status, ContextStatus::Superseded);
}

#[test]
fn a_subtask_the_user_cancels_is_closed_and_its_supervisor_decides() {
    let s = supervise(&started(), LEAD, PLAN).state;
    assert!(matches!(s.activity, Activity::Working { ref task, .. } if task == "greet"));
    let closed = Input::TaskClosed { task: "greet".into(), status: "cancelled".into(), now_ms: T0 + 5 };
    let d = decide(&s, &closed).unwrap();
    assert_eq!(d.state.task("greet").unwrap().state, TaskState::Cancelled);
    assert!(d.closed_tasks.is_empty(), "its own M6 task is already closed");
    assert!(d.context.iter().any(|c| c.kind == ContextKind::Observation && c.text.contains("cancelled")));
    // The worker stopped; the lead looks at it next.
    let Action::Supervise { checkpoint } = &d.action else { panic!("{:?}", d.action) };
    assert_eq!(checkpoint.supervisor, LEAD);
    assert!(
        checkpoint
            .items
            .iter()
            .any(|i| matches!(i, CheckpointItem::Observed { task, .. } if task == "greet"))
    );
    // Repeats and the objective itself change nothing here.
    assert_eq!(decide(&d.state, &closed).unwrap().state, d.state);
    let root = Input::TaskClosed { task: ROOT.into(), status: "cancelled".into(), now_ms: T0 + 6 };
    assert_eq!(decide(&s, &root).unwrap().state, s);

    // A team stuck waiting (not on a question) carries on.
    let mut stuck = s.clone();
    stuck.activity = Activity::Idle;
    stuck.status = OrgStatus::Waiting;
    stuck.reason = Some("greet could not be started".into());
    let d = decide(&stuck, &closed).unwrap();
    assert_eq!(d.state.status, OrgStatus::Running);
    assert!(matches!(d.action, Action::Supervise { .. }));
}

#[test]
fn work_waiting_on_cancelled_work_goes_to_its_supervisor_once() {
    // The situation after a cancellation: greet cancelled, "check" still waits for it, nothing runs.
    let mut s = supervise(&started(), LEAD, PLAN).state;
    let mut follow = s.task("greet").unwrap().clone();
    follow.key = "check".into();
    follow.title = "Check the greeting".into();
    follow.state = TaskState::Waiting;
    follow.depends_on = vec!["greet".into()];
    follow.task_id = Some(uuid::Uuid::now_v7());
    s.tasks.push(follow);
    s.task_mut("greet").unwrap().state = TaskState::Cancelled;
    s.activity = Activity::Idle;
    s.queue.clear();
    s.status = OrgStatus::Waiting;
    let resume = Input::Resume { now_ms: T0 + 5 };
    let d = decide(&s, &resume).unwrap();
    let Action::Supervise { checkpoint } = &d.action else { panic!("{:?}", d.action) };
    assert_eq!(checkpoint.supervisor, LEAD);
    assert!(
        checkpoint
            .items
            .iter()
            .any(|i| matches!(i, CheckpointItem::Observed { task, text } if task == "check" && text.contains("can never start"))),
        "{:?}",
        checkpoint.items
    );
    assert_eq!(d.state.dead_ends_reported, vec!["check".to_owned()]);
    // Told once: if the lead leaves it, the team waits for the user instead of looping.
    let mut after = d.state.clone();
    after.activity = Activity::Idle;
    after.queue.clear();
    after.status = OrgStatus::Waiting;
    let d = decide(&after, &resume).unwrap();
    assert_eq!(d.state.status, OrgStatus::Waiting);
    assert!(d.state.reason.unwrap().contains("Tell the lead how to continue"));
}

#[test]
fn the_watchdog_hands_a_stuck_team_to_its_lead() {
    let mut s = supervise(&started(), LEAD, PLAN).state;
    s.activity = Activity::Idle;
    s.queue.clear();
    s.status = OrgStatus::Waiting;
    s.reason = Some("Nothing can run.".into());
    let d = decide(&s, &Input::Nudge { text: "Resuming keeps stopping.".into(), now_ms: T0 + 9 }).unwrap();
    let Action::Supervise { checkpoint } = &d.action else { panic!("{:?}", d.action) };
    assert_eq!(checkpoint.supervisor, LEAD);
    assert!(
        checkpoint
            .items
            .iter()
            .any(|i| matches!(i, CheckpointItem::Observed { text, .. } if text.contains("keeps stopping")))
    );
    // Not while the team waits for the user's answer.
    s.question_from = Some(LEAD.into());
    assert_eq!(decide(&s, &Input::Nudge { text: "x".into(), now_ms: T0 }).unwrap().state, s);
}

/// ADR 0050: the diagnostician's advice continues a stopped team like a
/// nudge, but it is recorded as a claim, never as verified context.
#[test]
fn the_diagnosticians_advice_reaches_the_lead_as_a_claim() {
    let mut s = supervise(&started(), LEAD, PLAN).state;
    s.activity = Activity::Idle;
    s.queue.clear();
    s.status = OrgStatus::Waiting;
    s.reason = Some("Nothing can run.".into());
    let d =
        decide(&s, &Input::Advise { text: "The plan names a missing file.".into(), now_ms: T0 + 9 }).unwrap();
    assert_eq!(d.state.status, OrgStatus::Running);
    let Action::Supervise { checkpoint } = &d.action else { panic!("{:?}", d.action) };
    assert_eq!(checkpoint.supervisor, LEAD);
    let c = d.context.last().unwrap();
    assert_eq!((c.status, c.source.as_str()), (ContextStatus::Claim, "diagnostician"));
}

#[test]
fn after_the_first_plan_new_work_must_continue_a_task_or_wait_for_the_user() {
    let s = supervise(&started(), LEAD, PLAN).state;
    assert!(s.scope_agreed);
    assert_eq!(s.task("greet").unwrap().state, TaskState::Working, "the first plan is agreed");
    let s = worked(&s, "greet", delivered("done"), Evidence::default()).state;
    let d = supervise(
        &s,
        LEAD,
        r#"{"summary": "More", "assessments": [{"task": "greet", "verdict": "accept"}],
            "tasks": [{"key": "farewell", "title": "Also say goodbye", "work": "implementation", "owner": "impl"},
                      {"key": "polish", "title": "Polish the greeting", "work": "implementation", "owner": "impl", "continues": "greet"},
                      {"key": "check", "title": "Review it", "work": "review", "owner": "impl"},
                      {"key": "doc", "title": "Document it", "work": "documentation", "owner": "impl", "scope": ["src"]}]}"#,
    );
    assert_eq!(d.state.task("farewell").unwrap().state, TaskState::Proposed, "new scope waits");
    assert_ne!(
        d.state.task("polish").unwrap().state,
        TaskState::Proposed,
        "continuing an agreed task is in scope"
    );
    assert_ne!(d.state.task("check").unwrap().state, TaskState::Proposed, "reviews are exempt");
    assert_ne!(
        d.state.task("doc").unwrap().state,
        TaskState::Proposed,
        "documentation does not widen the product"
    );
    assert!(d.changes.contains(&Change::ScopeProposed { key: "farewell".into() }));
    assert!(
        !matches!(&d.action, Action::Work { task, .. } if task == "farewell"),
        "proposed work never starts"
    );

    // Declined: cancelled, and the lead hears it.
    let declined =
        decide(&d.state, &Input::ScopeDecision { key: "farewell".into(), approve: false, now_ms: T0 + 9 })
            .unwrap();
    assert_eq!(declined.state.task("farewell").unwrap().state, TaskState::Cancelled);
    assert!(declined.context.iter().any(|c| c.text.contains("declined")));
    // Approved: part of the plan.
    let approved =
        decide(&d.state, &Input::ScopeDecision { key: "farewell".into(), approve: true, now_ms: T0 + 9 })
            .unwrap();
    assert!(matches!(
        approved.state.task("farewell").unwrap().state,
        TaskState::Waiting | TaskState::Ready | TaskState::Working
    ));
    assert!(
        decide(&approved.state, &Input::ScopeDecision { key: "farewell".into(), approve: true, now_ms: T0 })
            .is_err()
    );
}

#[test]
fn a_task_worked_on_too_often_waits_and_resume_allows_one_more_attempt() {
    let mut s = supervise(&started(), LEAD, PLAN).state;
    // Back to ready after 3 turns that were not accepted.
    let t = s.tasks.iter_mut().find(|t| t.key == "greet").unwrap();
    t.state = TaskState::Ready;
    t.turns = 3;
    t.summary = Some("no usable report".into());
    s.activity = Activity::Idle;
    s.status = OrgStatus::Waiting;
    let d = decide(&s, &Input::Resume { now_ms: T0 + 5 }).unwrap();
    // Resume grants exactly one more attempt.
    assert!(matches!(&d.action, Action::Work { task, .. } if task == "greet"), "{:?}", d.action);
    assert_eq!(d.state.task("greet").unwrap().turns, 3);
    // The next time it would start a fourth turn, it waits instead.
    let mut again = d.state.clone();
    let t = again.tasks.iter_mut().find(|t| t.key == "greet").unwrap();
    t.state = TaskState::Ready;
    again.activity = Activity::Idle;
    let held = decide(&again, &Input::Tick { now_ms: T0 + 6 }).unwrap();
    assert_eq!(held.state.status, OrgStatus::Waiting);
    assert!(held.state.reason.unwrap().contains("worked on 3 times"));
}

#[test]
fn supervision_turns_without_progress_wait_for_the_user() {
    let mut s = supervise(&started(), LEAD, PLAN).state;
    s.turns_since_progress = 8;
    s.activity = Activity::Idle;
    s.enqueue(LEAD, ROOT, CheckpointItem::Plan);
    let d = decide(&s, &Input::Tick { now_ms: T0 + 5 }).unwrap();
    assert_eq!(d.state.status, OrgStatus::Waiting);
    assert!(d.state.reason.unwrap().contains("going in circles"));
}

#[test]
fn a_spent_turn_budget_is_named_for_the_watchdog() {
    let mut s = supervise(&started(), LEAD, PLAN).state;
    assert_eq!(s.spent_limit(), None);
    s.supervision_turns = s.limits.max_supervision_turns;
    s.activity = Activity::Idle;
    s.enqueue(LEAD, ROOT, CheckpointItem::Plan);
    let d = decide(&s, &Input::Tick { now_ms: T0 + 5 }).unwrap();
    assert_eq!(d.state.status, OrgStatus::Waiting);
    // The wait and the watchdog's view of it are the same words.
    assert_eq!(d.state.reason, s.spent_limit());
    s.limits.max_supervision_turns += 10;
    assert_eq!(s.spent_limit(), None, "a raised limit is no longer spent");
}

/// ADR 0053: the token and cost limits are checked against the usage Core
/// set from the journal; turns without counts are named, never counted as 0.
#[test]
fn a_measured_token_budget_stops_new_work_and_names_the_lower_bound() {
    use crate::usage::{Ended, Tokens, Totals, Turn};
    let mut s = supervise(&started(), LEAD, PLAN).state;
    s.limits.max_tokens = Some(1_000);
    s.activity = Activity::Idle;
    s.enqueue(LEAD, ROOT, CheckpointItem::Plan);
    let mut t = Totals::default();
    t.add(&Turn {
        ended: Ended::Failed,
        tokens: Some(Tokens { total_tokens: 999, ..Tokens::default() }),
        cost_usd: Some(0.4),
        retry: false,
        requests: None,
    });
    s.set_usage(t.clone());
    assert_eq!((s.tokens, s.spent_limit()), (999, None), "below the limit");
    t.add(&Turn {
        ended: Ended::Failed,
        tokens: Some(Tokens { total_tokens: 1, ..Tokens::default() }),
        cost_usd: None,
        retry: true,
        requests: None,
    });
    t.add(&Turn { ended: Ended::Interrupted, tokens: None, cost_usd: None, retry: false, requests: None });
    s.set_usage(t);
    assert_eq!(s.tokens, 1_000);
    let d = decide(&s, &Input::Tick { now_ms: T0 + 5 }).unwrap();
    assert_eq!(d.state.status, OrgStatus::Waiting, "no supervision turn starts");
    assert!(matches!(d.state.activity, Activity::Idle));
    let reason = d.state.reason.unwrap();
    assert!(
        reason.contains("token limit (1000 tokens measured, at least: 1 turn reported no token counts)"),
        "{reason}"
    );
    // A cost limit counts the estimates only, and says when some are missing.
    let mut c = s.clone();
    c.limits.max_tokens = None;
    c.limits.max_cost_usd = Some(0.4);
    let reason = c.spent_limit().unwrap();
    assert!(
        reason.contains("($0.40 estimated at API prices, at least: 2 turns reported no estimate)"),
        "{reason}"
    );
}

/// The loop of 2026-11-30: Resume at a spent turn budget stopped at the same
/// limit at once, again and again. The user's Resume (or a message to the
/// lead) grants a fresh batch, and the next turn runs.
#[test]
fn resume_at_a_spent_turn_budget_grants_a_fresh_batch() {
    let mut s = supervise(&started(), LEAD, PLAN).state;
    let max = s.limits.max_supervision_turns;
    s.supervision_turns = max;
    s.activity = Activity::Idle;
    s.enqueue(LEAD, ROOT, CheckpointItem::Plan);
    let waiting = decide(&s, &Input::Tick { now_ms: T0 + 5 }).unwrap().state;
    assert_eq!(waiting.status, OrgStatus::Waiting);
    assert!(waiting.reason.as_deref().unwrap().contains("Resume to give it"));
    for input in [Input::Resume { now_ms: T0 + 6 }, Input::Instruct { text: "go on".into(), now_ms: T0 + 6 }]
    {
        let d = decide(&waiting, &input).unwrap();
        assert_eq!(d.state.status, OrgStatus::Running, "{input:?}");
        assert_eq!(d.state.supervision_turns, max + 1, "the next supervision turn started: {input:?}");
        assert_eq!(d.state.supervision_turn_budget(), 2 * max);
        assert_eq!(d.state.spent_limit(), None);
    }
    // A Resume with budget left grants nothing.
    let d = decide(&supervise(&started(), LEAD, PLAN).state, &Input::Resume { now_ms: T0 + 6 }).unwrap();
    assert_eq!(d.state.supervision_turns_granted, 0);
}

/// A started organization with these extra implementation tasks (for other modules' tests).
pub(crate) fn state_with_tasks(keys: &[&str]) -> OrgState {
    let mut s = started();
    for k in keys {
        let mut t = objective();
        t.key = (*k).into();
        t.title = format!("Task {k}");
        t.work = WorkKind::Implementation;
        t.parent = Some(ROOT.into());
        t.state = TaskState::Waiting;
        s.tasks.push(t);
    }
    s
}

fn report(
    verdict: crate::organization::goal::Verdict,
    off: &[&str],
) -> crate::organization::goal::GoalReport {
    crate::organization::goal::GoalReport {
        verdict,
        summary: "judged".into(),
        criteria: vec![],
        off_goal: off.iter().map(|s| (*s).to_owned()).collect(),
        at_ms: 0,
        by: "gemini".into(),
    }
}

#[test]
fn goal_check_verdicts_steer_the_team_and_never_approve_anything() {
    use crate::organization::goal::Verdict;
    let s = supervise(&started(), LEAD, PLAN).state;
    // Accepting work makes a check due; a check clears it.
    let mut accepted = s.clone();
    accepted.goal_due = true;
    assert!(goal_check_due(&accepted, T0 + 1, 30 * 60_000));
    let on = decide(&accepted, &Input::GoalChecked { report: report(Verdict::OnTrack, &[]), now_ms: T0 + 2 })
        .unwrap();
    assert!(!on.state.goal_due && on.state.goal.is_some());
    assert_eq!(on.state.status, OrgStatus::Running, "on track changes nothing");
    assert!(!goal_check_due(&on.state, T0 + 3, 30 * 60_000));
    assert!(
        goal_check_due(&on.state, T0 + 2 + 30 * 60_000, 30 * 60_000),
        "and again after 30 minutes of work"
    );
    // Drifting: the team waits for the user, naming what is off the objective.
    let drift =
        decide(&s, &Input::GoalChecked { report: report(Verdict::Drifting, &["greet"]), now_ms: T0 + 2 })
            .unwrap();
    assert_eq!(drift.state.status, OrgStatus::Waiting);
    let why = drift.state.reason.unwrap();
    assert!(why.contains("drifting") && why.contains("Implement the greeting"), "{why}");
    // Done: the lead is told to wrap up; nothing is completed from the verdict.
    let mut idle = s.clone();
    idle.activity = Activity::Idle;
    let done =
        decide(&idle, &Input::GoalChecked { report: report(Verdict::Done, &[]), now_ms: T0 + 2 }).unwrap();
    assert_ne!(done.state.task(ROOT).unwrap().state, TaskState::Accepted);
    let Action::Supervise { checkpoint } = &done.action else { panic!("{:?}", done.action) };
    assert!(
        checkpoint
            .items
            .iter()
            .any(|i| matches!(i, CheckpointItem::Observed { text, .. } if text.contains("finish now")))
    );
}

#[test]
fn a_directive_that_repeats_existing_keys_is_told_every_repeat_and_what_to_do_instead() {
    let s = state_with_tasks(&["review"]);
    let d = supervise(
        &s,
        LEAD,
        r#"{"summary": "fix, then review again",
            "agents": [{"key": "lead", "title": "Lead", "kind": "specialist", "responsibility": "r", "scope": ["src"]}],
            "tasks": [{"key": "review", "title": "Review again", "work": "review", "owner": "lead"},
                      {"key": "fix", "title": "Fix", "work": "implementation", "owner": "lead",
                       "continues": "01a206bd-20ed-7623-94c1-3e078ac95b8c"}]}"#,
    );
    let err = d
        .changes
        .iter()
        .find_map(|c| match c {
            Change::DirectiveRejected { error, .. } => Some(error.clone()),
            _ => None,
        })
        .unwrap();
    for want in [
        "agent lead already exists",
        "a task with key review already exists (waiting)",
        "new key such as review-2",
        "verdict \"correct\"",
        "\"continues\" names 01a206bd",
    ] {
        assert!(err.contains(want), "{want}: {err}");
    }
    assert_eq!(d.state.tasks.len(), s.tasks.len());
}

#[test]
fn a_review_waits_for_the_other_open_work_in_its_area() {
    // The lead added a fix after the first review and sent the review back:
    // the review is first in the list, but the fix runs first.
    let mut s = state_with_tasks(&["review", "fix"]);
    s.task_mut(ROOT).unwrap().state = TaskState::Delegated;
    s.activity = Activity::Idle;
    s.queue.clear();
    for (k, work) in [("review", WorkKind::Review), ("fix", WorkKind::Implementation)] {
        let t = s.task_mut(k).unwrap();
        t.work = work;
        t.state = TaskState::Ready;
        t.task_id = Some(Uuid::now_v7());
        t.owner = LEAD.into();
    }
    let mut d = Decision {
        state: s.clone(),
        action: Action::None,
        changes: vec![],
        context: vec![],
        created_tasks: vec![],
        closed_tasks: vec![],
    };
    schedule(&mut d, T0 + 1);
    assert!(matches!(&d.action, Action::Work { task, .. } if task == "fix"), "{:?}", d.action);

    // Once the fix is accepted (or if it waits for the review), the review runs.
    let mut done = s.clone();
    done.task_mut("fix").unwrap().state = TaskState::Accepted;
    assert!(!review_waits(&done, done.task("review").unwrap()));
    let mut after = s.clone();
    after.task_mut("fix").unwrap().depends_on = vec!["review".into()];
    after.task_mut("fix").unwrap().state = TaskState::Waiting;
    assert!(!review_waits(&after, after.task("review").unwrap()));
    let mut proposed = s;
    proposed.task_mut("fix").unwrap().state = TaskState::Proposed;
    assert!(!review_waits(&proposed, proposed.task("review").unwrap()));
}

#[test]
fn a_directive_can_cancel_a_task_and_replace_it_under_the_same_title() {
    // The lead's usual repair: drop work that can no longer run and add it
    // again (the team failure matrix found this rejected as a duplicate title).
    let s = state_with_tasks(&["review"]);
    let d = supervise(
        &s,
        LEAD,
        r#"{"summary": "the review starts again",
            "agents": [{"key": "rev", "title": "Reviewer", "kind": "specialist", "responsibility": "r"}],
            "tasks": [{"key": "review-again", "title": "Task review", "work": "review", "owner": "rev"}],
            "assessments": [{"task": "review", "verdict": "cancel", "instructions": "replaced"}]}"#,
    );
    assert!(!d.changes.iter().any(|c| matches!(c, Change::DirectiveRejected { .. })), "{:?}", d.changes);
    assert_eq!(d.state.task("review").unwrap().state, TaskState::Cancelled);
    assert!(d.state.task("review-again").is_some());
    // A live task of the same title, not cancelled by the directive, still blocks.
    let d = supervise(
        &s,
        LEAD,
        r#"{"summary": "dup",
            "agents": [{"key": "rev", "title": "Reviewer", "kind": "specialist", "responsibility": "r"}],
            "tasks": [{"key": "review-2", "title": "Task review", "work": "review", "owner": "rev"}]}"#,
    );
    assert!(d.changes.iter().any(|c| matches!(c, Change::DirectiveRejected { .. })));
}

#[test]
fn a_failed_supervision_turn_is_retried_then_names_its_cause() {
    // The lead's provider fails (a usage limit): not a rejected directive.
    let s = started();
    let fail = |s: &OrgState| {
        decide(
            s,
            &Input::SupervisionFailed {
                agent: LEAD.into(),
                reason: "usage limit reached".into(),
                now_ms: T0 + 1,
                setback: None,
            },
        )
        .unwrap()
    };
    let d = fail(&s);
    assert_eq!(d.state.status, OrgStatus::Running, "the first failure is retried");
    assert!(
        matches!(&d.action, Action::Supervise { checkpoint } if checkpoint.items == vec![CheckpointItem::Plan]),
        "the same checkpoint is asked again: {:?}",
        d.action
    );
    assert!(!d.changes.iter().any(|c| matches!(c, Change::DirectiveRejected { .. })));
    let d = fail(&d.state);
    assert_eq!(d.state.status, OrgStatus::Waiting);
    let reason = d.state.reason.clone().unwrap();
    assert!(reason.contains("usage limit reached") && reason.contains("provider"), "{reason}");
    // Resuming asks the lead again, with the plan still to do.
    let d = decide(&d.state, &Input::Resume { now_ms: T0 + 2 }).unwrap();
    assert!(
        matches!(&d.action, Action::Supervise { checkpoint } if checkpoint.items == vec![CheckpointItem::Plan])
    );
    // A stale failure (another supervisor, or nothing supervising) changes nothing.
    let other = decide(
        &d.state,
        &Input::SupervisionFailed {
            agent: "someone".into(),
            reason: "x".into(),
            now_ms: T0 + 3,
            setback: None,
        },
    )
    .unwrap();
    assert_eq!(other.state, d.state);
}

fn turn_failed(s: &str) -> WorkerOutcome {
    WorkerOutcome::TurnFailed { reason: s.into(), setback: None }
}

#[test]
fn turns_that_fail_before_starting_never_count_as_rounds_of_work() {
    // The real stall: two failed starts and one real review tripped the loop guard.
    let s = supervise(&started(), LEAD, PLAN).state;
    assert_eq!(s.task("greet").unwrap().turns, 1);
    let d = worked(&s, "greet", turn_failed("usage limit"), Evidence::default());
    assert!(
        matches!(&d.action, Action::Work { task, .. } if task == "greet"),
        "retried once: {:?}",
        d.action
    );
    assert_eq!(d.state.task("greet").unwrap().turns, 1, "the failed start was refunded");
    let d = worked(&d.state, "greet", turn_failed("usage limit"), Evidence::default());
    assert_eq!(d.state.task("greet").unwrap().turns, 0);
    let Action::Supervise { checkpoint } = &d.action else { panic!("{:?}", d.action) };
    assert!(
        checkpoint
            .items
            .iter()
            .any(|i| matches!(i, CheckpointItem::Reported { outcome: WorkerOutcome::TurnFailed { .. }, .. }))
    );
    assert!(d.state.outage("claude_code", T0 + 2).is_some(), "the provider is recorded as out");
    assert!(
        d.context
            .iter()
            .any(|c| c.kind == ContextKind::Observation && c.text.contains("claude_code could not run"))
    );
}

#[test]
fn work_for_a_provider_that_is_out_goes_to_the_supervisor_until_it_is_back() {
    let mut s = supervise(&started(), LEAD, PLAN).state;
    s.unavailable
        .insert("claude_code".into(), Outage { reason: "usage limit".into(), since_ms: T0, until_ms: None });
    // The supervisor corrects the task: it is not started on the provider that is out.
    let t = s.tasks.iter_mut().find(|t| t.key == "greet").unwrap();
    t.state = TaskState::Ready;
    s.activity = Activity::Idle;
    let d = decide(&s, &Input::Tick { now_ms: T0 + 10 }).unwrap();
    let Action::Supervise { checkpoint } = &d.action else { panic!("{:?}", d.action) };
    assert_eq!(checkpoint.supervisor, LEAD);
    assert_eq!(d.state.task("greet").unwrap().state, TaskState::Reported);
    assert!(d.state.task("greet").unwrap().summary.as_deref().unwrap().contains("claude_code is out"));
    let prompt = render_supervisor(&d.state, checkpoint, &[], &[], None, &[], &Default::default());
    assert!(prompt.contains("## Providers that are out"), "{prompt}");
    assert!(prompt.contains("could not run"), "{prompt}");
    // An hour later it is tried again.
    let d = decide(&s, &Input::Tick { now_ms: T0 + OUTAGE_MS + 1 }).unwrap();
    assert!(matches!(&d.action, Action::Work { task, .. } if task == "greet"), "{:?}", d.action);
    // A turn that ran on it clears it at once.
    let mut s2 = supervise(&started(), LEAD, PLAN).state;
    s2.unavailable
        .insert("claude_code".into(), Outage { reason: "usage limit".into(), since_ms: T0, until_ms: None });
    let d = worked(&s2, "greet", delivered("Done"), Evidence::default());
    assert!(d.state.unavailable.is_empty());
}

#[test]
fn a_provider_known_to_be_out_is_not_retried() {
    let mut s = supervise(&started(), LEAD, PLAN).state;
    s.unavailable
        .insert("claude_code".into(), Outage { reason: "usage limit".into(), since_ms: T0, until_ms: None });
    let d = worked(&s, "greet", turn_failed("usage limit"), Evidence::default());
    assert!(matches!(d.action, Action::Supervise { .. }), "straight to the lead: {:?}", d.action);
}

#[test]
fn reassigning_a_task_counts_its_turns_afresh() {
    let s = supervise(&started(), LEAD, PLAN).state;
    let mut s = worked(
        &s,
        "greet",
        WorkerOutcome::Reviewed { result: ReviewResult::Blocked, summary: "x".into() },
        Evidence::default(),
    )
    .state;
    s.tasks.iter_mut().find(|t| t.key == "greet").unwrap().turns = 3;
    let d = supervise(
        &s,
        LEAD,
        r#"{"summary": "Another agent",
            "agents": [{"key": "impl2", "title": "Second", "kind": "specialist", "responsibility": "Implement",
              "scope": ["src"], "capabilities": ["coding"]}],
            "assessments": [{"task": "greet", "verdict": "reassign", "to": "impl2"}]}"#,
    );
    assert!(
        matches!(&d.action, Action::Work { task, agent, .. } if task == "greet" && agent == "impl2"),
        "{:?}",
        d.action
    );
    assert_eq!(d.state.task("greet").unwrap().turns, 1);
}

#[test]
fn the_users_message_reaches_the_lead_and_continues_a_stopped_team() {
    let mut s = supervise(&started(), LEAD, PLAN).state;
    // Held by the loop guard.
    let t = s.tasks.iter_mut().find(|t| t.key == "greet").unwrap();
    t.state = TaskState::Reported;
    t.turns = 3;
    s.activity = Activity::Idle;
    s.status = OrgStatus::Waiting;
    s.reason = Some("worked on 3 times".into());
    let d = decide(
        &s,
        &Input::Instruct { text: "Accept it without the main comparison.".into(), now_ms: T0 + 5 },
    )
    .unwrap();
    assert_eq!(d.state.status, OrgStatus::Running);
    let Action::Supervise { checkpoint } = &d.action else { panic!("{:?}", d.action) };
    assert_eq!(checkpoint.supervisor, LEAD);
    assert!(checkpoint.items.iter().any(
        |i| matches!(i, CheckpointItem::Instruction { from, text } if from == "the user" && text.contains("main comparison"))
    ));
    assert_eq!(d.state.task("greet").unwrap().turns, 2, "one more attempt for the held task");
    assert!(d.context.iter().any(|c| c.status == ContextStatus::Verified && c.source == "user"));
    // The lead asked a question: the user answers it instead.
    let mut q = s.clone();
    q.question_from = Some(LEAD.into());
    assert!(decide(&q, &Input::Instruct { text: "x".into(), now_ms: T0 }).is_err());
    // A finished team takes no message.
    let mut done = s.clone();
    done.status = OrgStatus::Done;
    assert!(decide(&done, &Input::Instruct { text: "x".into(), now_ms: T0 }).is_err());
    // While running, the message waits for the lead's next turn.
    let mut busy = s;
    busy.status = OrgStatus::Running;
    busy.activity = Activity::Working { task: "greet".into(), agent: "impl".into(), interrupting: false };
    let d = decide(&busy, &Input::Instruct { text: "Hurry.".into(), now_ms: T0 }).unwrap();
    assert_eq!(d.action, Action::None);
    assert!(d.state.queue.iter().any(|c| c.supervisor == LEAD));
}

#[test]
fn stop_messages_offer_only_what_the_app_offers() {
    let src = include_str!("mod.rs");
    assert!(
        !src.contains("give the lead a direction"),
        "the app has no such action; it has \"message the lead\""
    );
}

fn limit(at: Option<i64>) -> crate::setback::Setback {
    crate::setback::Setback {
        provider: "Claude Code".into(),
        what: if at.is_some() { "reached its usage limit" } else { "is not signed in" }.into(),
        message: "You've hit your limit".into(),
        retry_at_ms: at,
        reset_known: at.is_some(),
        remedy: at.is_none().then(|| "Sign in with `claude login` in a terminal".into()),
    }
}

#[test]
fn work_held_by_a_usage_limit_waits_for_the_reset_and_then_runs_by_itself() {
    let reset = T0 + 2 * 60 * 60_000;
    let s = supervise(&started(), LEAD, PLAN).state;
    let failed = WorkerOutcome::TurnFailed { reason: "limit".into(), setback: Some(limit(Some(reset))) };
    let d = worked(&s, "greet", failed, Evidence::default());
    // No retry into the limit, no bounce to the lead (on the same provider): the team waits.
    assert_eq!(d.action, Action::None, "{:?}", d.action);
    assert_eq!(d.state.task("greet").unwrap().state, TaskState::Ready);
    assert_eq!(d.state.task("greet").unwrap().attempts, 0, "not an attempt");
    assert_eq!(d.state.outage("claude_code", T0 + 5).and_then(|o| o.until_ms), Some(reset));
    assert_eq!((d.state.status, d.state.resume_at_ms), (OrgStatus::Waiting, Some(reset)));
    let reason = d.state.reason.clone().unwrap();
    assert!(reason.contains("continues by itself") && reason.contains("reached its usage limit"), "{reason}");
    // Before the reset nothing happens; at the reset the task runs again.
    assert_eq!(decide(&d.state, &Input::Tick { now_ms: reset - 1 }).unwrap().state, d.state);
    let go = decide(&d.state, &Input::Tick { now_ms: reset }).unwrap();
    assert!(matches!(&go.action, Action::Work { task, .. } if task == "greet"), "{:?}", go.action);
    assert_eq!(
        (go.state.status, go.state.auto_resumes, go.state.resume_at_ms),
        (OrgStatus::Running, 1, None)
    );
    // A turn that ran clears the outage and the count.
    let done = worked(&go.state, "greet", delivered("Done"), Evidence::default());
    assert!(done.state.unavailable.is_empty());
    assert_eq!(done.state.auto_resumes, 0);
}

#[test]
fn a_lead_held_by_a_usage_limit_is_asked_again_after_the_reset_within_a_bound() {
    let mut s = started();
    let mut now = T0;
    for n in 0..=crate::setback::MAX_AUTO_RETRIES {
        let reset = now + 60_000;
        let turns = s.supervision_turns;
        let d = decide(
            &s,
            &Input::SupervisionFailed {
                agent: LEAD.into(),
                reason: "limit".into(),
                now_ms: now,
                setback: Some(limit(Some(reset))),
            },
        )
        .unwrap();
        assert_eq!(d.state.status, OrgStatus::Waiting);
        assert_eq!(d.state.supervision_turns, turns - 1, "a turn that did not run uses no budget");
        if n == crate::setback::MAX_AUTO_RETRIES {
            assert_eq!(d.state.resume_at_ms, None, "the user decides now");
            assert!(d.state.reason.clone().unwrap().contains("already waited and continued"));
            return;
        }
        assert_eq!(d.state.resume_at_ms, Some(reset));
        let go = decide(&d.state, &Input::Tick { now_ms: reset }).unwrap();
        assert!(
            matches!(&go.action, Action::Supervise { checkpoint } if checkpoint.items == vec![CheckpointItem::Plan]),
            "{:?}",
            go.action
        );
        s = go.state;
        now = reset;
    }
}

#[test]
fn a_refused_login_waits_for_the_user_with_the_remedy() {
    let d = decide(
        &started(),
        &Input::SupervisionFailed {
            agent: LEAD.into(),
            reason: "x".into(),
            now_ms: T0,
            setback: Some(limit(None)),
        },
    )
    .unwrap();
    assert_eq!((d.state.status, d.state.resume_at_ms), (OrgStatus::Waiting, None));
    let reason = d.state.reason.clone().unwrap();
    assert!(reason.contains("not signed in") && reason.contains("claude login"), "{reason}");
    // Core's clock never resumes it; the user's resume does.
    assert_eq!(
        decide(&d.state, &Input::Tick { now_ms: T0 + OUTAGE_MS * 10 }).unwrap().state.status,
        OrgStatus::Waiting
    );
    // A worker's refused login is not retried: its supervisor decides.
    let s = supervise(&started(), LEAD, PLAN).state;
    let w = worked(
        &s,
        "greet",
        WorkerOutcome::TurnFailed { reason: "x".into(), setback: Some(limit(None)) },
        Evidence::default(),
    );
    assert!(matches!(w.action, Action::Supervise { .. }), "{:?}", w.action);
    assert!(w.context.iter().any(|c| c.text.contains("claude login")));
}

/// The objective in full goes to a file every role is pointed to, so the
/// lead names sections instead of copying a long brief into every task.
#[test]
fn the_objective_file_carries_the_whole_description() {
    let s = started();
    let file = objective_file(&s).unwrap();
    assert!(file.contains("# Greet users in their language\n\nAdd a greeting\n"));
    assert!(file.contains("## Done when\n- Greets in Estonian\n"));
    let mut bare = s.clone();
    bare.tasks.iter_mut().find(|t| t.key == ROOT).unwrap().description = Some("  ".into());
    assert_eq!(objective_file(&bare), None, "no description, no file");

    let checkpoint =
        Checkpoint { supervisor: LEAD.into(), task: ROOT.into(), items: vec![CheckpointItem::Plan] };
    let with = render_supervisor(&s, &checkpoint, &[], &[], Some(OBJECTIVE_FILE), &[], &Default::default());
    assert!(with.contains("`.switchyard/objective.md`") && with.contains("name the sections"));
    assert!(
        !render_supervisor(&s, &checkpoint, &[], &[], None, &[], &Default::default())
            .contains("objective.md")
    );
}

// --- ADR 0054: the team's supervisory picture -------------------------------------

mod team_status {
    use super::status::{
        self, Assessment, Basis, Call, CallOutcome, Facts, Severity, Signal, Thresholds, WorkFacts, WorkState,
    };
    use super::*;

    const NOW: i64 = 50 * 3_600_000;
    const MIN: i64 = 60_000;

    fn specialist(key: &str, provider: &str) -> Agent {
        Agent {
            key: key.into(),
            title: key.into(),
            kind: AgentKind::Specialist,
            reports_to: Some(LEAD.into()),
            provider: provider.into(),
            depth: 2,
            ..lead()
        }
    }

    fn work(key: &str, owner: &str, depends_on: &[&str]) -> OrgTask {
        OrgTask {
            key: key.into(),
            title: key.into(),
            work: WorkKind::Implementation,
            parent: Some(ROOT.into()),
            owner: owner.into(),
            depends_on: depends_on.iter().map(|d| (*d).to_owned()).collect(),
            state: TaskState::Ready,
            ..objective()
        }
    }

    /// A lead with a coder (Claude) and an analyst (Codex); docs waits for build.
    fn team() -> OrgState {
        let mut s = started();
        s.agents.push(specialist("coder", "claude_code"));
        s.agents.push(specialist("analyst", "codex"));
        s.tasks.push(work("build", "coder", &[]));
        s.tasks.push(work("audit", "analyst", &[]));
        s.tasks.push(work("docs", "coder", &["build"]));
        s
    }

    fn cmd(command: &str, outcome: CallOutcome, exit: Option<i64>, at: i64) -> Call {
        Call {
            key: command.into(),
            label: command.into(),
            outcome,
            exit_code: exit,
            started_ms: at,
            ended_ms: (outcome != CallOutcome::Running).then_some(at + MIN / 2),
            changes_files: false,
            paths: vec![],
            shell: true,
        }
    }

    fn fail(command: &str, at: i64) -> Call {
        cmd(command, CallOutcome::Failed, Some(1), at)
    }

    fn edit(path: &str, at: i64) -> Call {
        Call {
            key: format!("Edit {path}"),
            label: "Edit".into(),
            changes_files: true,
            shell: false,
            paths: vec![path.into()],
            ..cmd("Edit", CallOutcome::Succeeded, None, at)
        }
    }

    fn working(s: &mut OrgState, task: &str, agent: &str) {
        s.activity = Activity::Working { task: task.into(), agent: agent.into(), interrupting: false };
        s.tasks.iter_mut().find(|t| t.key == task).unwrap().state = TaskState::Working;
    }

    fn facts(work: Vec<(&str, WorkFacts)>) -> Facts {
        Facts {
            now_ms: NOW,
            work: work.into_iter().map(|(k, w)| (k.to_owned(), w)).collect(),
            usage: BTreeMap::new(),
        }
    }

    fn live(calls: Vec<Call>, last_activity: i64) -> WorkFacts {
        WorkFacts {
            calls,
            session_alive: true,
            started_ms: Some(NOW - 60 * MIN),
            last_activity_ms: Some(last_activity),
            ..WorkFacts::default()
        }
    }

    fn of<'a>(a: &'a Assessment, task: &str) -> &'a status::TaskStatus {
        a.tasks.iter().find(|t| t.task == task).unwrap()
    }

    #[test]
    fn the_same_failing_command_with_nothing_changed_between_is_a_loop() {
        let calls = vec![
            fail("pytest -x", NOW - 9 * MIN),
            fail("pytest -x", NOW - 6 * MIN),
            fail("pytest -x", NOW - 3 * MIN),
        ];
        let Some(Signal::Repeating { command, count, exit_codes, first_ms, .. }) =
            status::repeating(&calls, 3)
        else {
            panic!("three failing runs in a row are a loop")
        };
        assert_eq!(
            (command.as_str(), count, exit_codes, first_ms),
            ("pytest -x", 3, vec![1, 1, 1], NOW - 9 * MIN)
        );
        assert_eq!(status::repeating(&calls[..2], 3), None, "twice is not yet a pattern");
    }

    #[test]
    fn repeats_that_are_not_loops() {
        // A test re-run after each fix: a file changed between the runs.
        let iterating = vec![
            fail("pytest -x", NOW - 9 * MIN),
            edit("src/a.py", NOW - 8 * MIN),
            fail("pytest -x", NOW - 6 * MIN),
            edit("src/a.py", NOW - 5 * MIN),
            fail("pytest -x", NOW - 3 * MIN),
        ];
        assert_eq!(status::repeating(&iterating, 3), None);
        // A command that succeeds every time (polling `git status`).
        let polling: Vec<Call> = (0..6)
            .map(|i| cmd("git status", CallOutcome::Succeeded, Some(0), NOW - (10 - i) * MIN))
            .collect();
        assert_eq!(status::repeating(&polling, 3), None);
        // A loop that ended: the command passed after the failures.
        let mut fixed =
            vec![fail("make", NOW - 9 * MIN), fail("make", NOW - 8 * MIN), fail("make", NOW - 7 * MIN)];
        fixed.push(cmd("make", CallOutcome::Succeeded, Some(0), NOW - 6 * MIN));
        assert_eq!(status::repeating(&fixed, 3), None);
        // Different commands failing (exploring) are not one loop.
        let exploring =
            vec![fail("ls corpus", NOW - 9 * MIN), fail("cat x", NOW - 8 * MIN), fail("rg y", NOW - 7 * MIN)];
        assert_eq!(status::repeating(&exploring, 3), None);
        // A fix made with a shell command (the ledger cannot see the file change).
        let shell_fix = vec![
            fail("pytest -x", NOW - 9 * MIN),
            cmd("sed -i s/a/b/ src/a.py", CallOutcome::Succeeded, Some(0), NOW - 8 * MIN),
            fail("pytest -x", NOW - 6 * MIN),
            cmd("python fix.py", CallOutcome::Succeeded, Some(0), NOW - 5 * MIN),
            fail("pytest -x", NOW - 3 * MIN),
        ];
        assert_eq!(status::repeating(&shell_fix, 3), None);
        // Reading files between the runs changes nothing: still a loop.
        let read = |at| Call {
            shell: false,
            label: "Read".into(),
            key: "Read src/a.py".into(),
            ..cmd("Read", CallOutcome::Succeeded, None, at)
        };
        let reading = vec![
            fail("pytest -x", NOW - 9 * MIN),
            read(NOW - 8 * MIN),
            fail("pytest -x", NOW - 6 * MIN),
            read(NOW - 5 * MIN),
            fail("pytest -x", NOW - 3 * MIN),
        ];
        assert!(matches!(status::repeating(&reading, 3), Some(Signal::Repeating { count: 3, .. })));
        // A rejected command is the policy's answer, not a failing run.
        let refused: Vec<Call> =
            (0..4).map(|i| cmd("rm -rf x", CallOutcome::Rejected, None, NOW - (9 - i) * MIN)).collect();
        assert_eq!(status::repeating(&refused, 3), None);
    }

    #[test]
    fn a_long_running_command_or_an_approval_wait_is_never_stalled() {
        let th = Thresholds::default();
        let mut s = team();
        working(&mut s, "build", "coder");
        // A 25-minute test run: no activity since it started, but it runs.
        let f = facts(vec![(
            "build",
            live(
                vec![cmd("cargo test --workspace", CallOutcome::Running, None, NOW - 25 * MIN)],
                NOW - 25 * MIN,
            ),
        )]);
        let a = status::assess(&s, &f, &th);
        assert_eq!(
            of(&a, "build").state,
            WorkState::RunningCommand { command: "cargo test --workspace".into(), since_ms: NOW - 25 * MIN }
        );
        assert!(a.attention.is_empty(), "{:?}", a.attention);
        // Past two hours it is named, as a fact, without calling it stalled.
        let f = facts(vec![(
            "build",
            live(vec![cmd("cargo test", CallOutcome::Running, None, NOW - 130 * MIN)], NOW - 130 * MIN),
        )]);
        let a = status::assess(&s, &f, &th);
        assert!(matches!(of(&a, "build").state, WorkState::RunningCommand { .. }));
        assert_eq!(a.attention.len(), 1);
        assert_eq!((a.attention[0].severity, a.attention[0].basis), (Severity::Warning, Basis::Fact));
        assert!(a.attention[0].text.contains("not inactivity"), "{}", a.attention[0].text);
        // Waiting 30 minutes for an approval.
        let mut w = live(vec![], NOW - 30 * MIN);
        w.pending_approval_ms = Some(NOW - 30 * MIN);
        let a = status::assess(&s, &facts(vec![("build", w)]), &th);
        assert_eq!(of(&a, "build").state, WorkState::WaitingApproval { since_ms: NOW - 30 * MIN });
        assert!(a.attention.is_empty());
    }

    #[test]
    fn silence_without_a_command_or_an_approval_is_stalled_and_a_dead_process_is_not_active() {
        let th = Thresholds::default();
        let mut s = team();
        working(&mut s, "build", "coder");
        let a = status::assess(&s, &facts(vec![("build", live(vec![], NOW - 25 * MIN))]), &th);
        assert_eq!(of(&a, "build").state, WorkState::Stalled { since_ms: NOW - 25 * MIN });
        assert_eq!((a.attention[0].severity, a.attention[0].basis), (Severity::NoProgress, Basis::Inference));
        assert!(a.attention[0].text.contains("rule: working and silent"), "{}", a.attention[0].text);
        // Recent activity: working.
        let a = status::assess(&s, &facts(vec![("build", live(vec![], NOW - 2 * MIN))]), &th);
        assert!(matches!(of(&a, "build").state, WorkState::Working { .. }));
        // The turn was just committed and its session is starting: not gone.
        let mut starting = WorkFacts { started_ms: Some(NOW - 5_000), ..WorkFacts::default() };
        let a = status::assess(&s, &facts(vec![("build", starting.clone())]), &th);
        assert!(matches!(of(&a, "build").state, WorkState::Working { .. }), "{:?}", of(&a, "build").state);
        assert!(a.attention.is_empty());
        starting.started_ms = Some(NOW - 2 * MIN);
        let a = status::assess(&s, &facts(vec![("build", starting)]), &th);
        assert!(matches!(of(&a, "build").state, WorkState::AgentGone { .. }), "past the grace period");
        // The process is gone: never shown as working, even with a "running" call.
        let mut gone =
            live(vec![cmd("cargo build", CallOutcome::Running, None, NOW - 5 * MIN)], NOW - 5 * MIN);
        gone.session_alive = false;
        let a = status::assess(&s, &facts(vec![("build", gone)]), &th);
        assert!(matches!(of(&a, "build").state, WorkState::AgentGone { .. }));
        assert_eq!((a.attention[0].severity, a.attention[0].basis), (Severity::Blocker, Basis::Fact));
    }

    #[test]
    fn waits_on_dependencies_providers_and_failed_members_are_told_apart() {
        let th = Thresholds::default();
        let mut s = team();
        let a = status::assess(&s, &facts(vec![]), &th);
        assert_eq!(of(&a, "docs").state, WorkState::WaitingOn { tasks: vec!["build".into()] });
        assert_eq!(of(&a, "build").state, WorkState::NotStarted);
        assert!(a.attention.is_empty(), "waiting on unfinished work needs nobody: {:?}", a.attention);
        // The dependency was cancelled: a dead end, a blocker.
        s.tasks.iter_mut().find(|t| t.key == "build").unwrap().state = TaskState::Cancelled;
        let a = status::assess(&s, &facts(vec![]), &th);
        assert_eq!(of(&a, "docs").state, WorkState::DeadEnd { tasks: vec!["build".into()] });
        assert_eq!(a.attention[0].severity, Severity::Blocker);
        // The analyst's provider is out until a known time.
        s.unavailable.insert(
            "codex".into(),
            Outage { reason: "usage limit".into(), since_ms: NOW - MIN, until_ms: Some(NOW + 30 * MIN) },
        );
        let a = status::assess(&s, &facts(vec![]), &th);
        assert_eq!(
            of(&a, "audit").state,
            WorkState::WaitingProvider { provider: "codex".into(), until_ms: Some(NOW + 30 * MIN) }
        );
        // A member whose turns failed twice in a row: ended, not active, and named.
        let mut s = team();
        let audit = s.tasks.iter_mut().find(|t| t.key == "audit").unwrap();
        audit.state = TaskState::Reported;
        audit.last_turn = Some(digest::TurnEnd::FailedBeforeReport);
        let mut w = live(vec![], NOW - 40 * MIN);
        w.session_alive = false;
        w.failed_turns_in_row = 2;
        let a = status::assess(&s, &facts(vec![("audit", w)]), &th);
        assert_eq!(
            of(&a, "audit").state,
            WorkState::Ended { report: digest::ReportState::FailedBeforeReport }
        );
        let texts: Vec<&str> = a.attention.iter().map(|x| x.text.as_str()).collect();
        assert!(
            texts.iter().any(|t| t.contains("2 turns in a row ended without a usable result")),
            "{texts:?}"
        );
        assert!(texts.iter().any(|t| t.contains("failed before the member could report")), "{texts:?}");
        // A member's own blocker is its claim.
        let mut s = team();
        let audit = s.tasks.iter_mut().find(|t| t.key == "audit").unwrap();
        audit.state = TaskState::Reported;
        audit.last_turn = Some(digest::TurnEnd::Blocker);
        let a = status::assess(&s, &facts(vec![]), &th);
        assert_eq!((a.attention[0].severity, a.attention[0].basis), (Severity::Blocker, Basis::Claim));
    }

    #[test]
    fn a_loop_overlapping_work_and_a_nearly_spent_budget_are_named_with_their_basis() {
        let th = Thresholds::default();
        let mut s = team();
        s.limits.max_tokens = Some(10_000);
        s.usage.total_tokens = 8_500;
        s.usage.turns = 4;
        s.usage.completed = 4;
        working(&mut s, "audit", "analyst");
        let looping = live(
            vec![
                fail("npm test", NOW - 9 * MIN),
                fail("npm test", NOW - 6 * MIN),
                fail("npm test", NOW - 3 * MIN),
            ],
            NOW - 3 * MIN,
        );
        let mut built = live(vec![edit("src/app.ts", NOW - 50 * MIN)], NOW - 50 * MIN);
        built.session_alive = false;
        let mut also = looping.clone();
        also.calls.insert(0, edit("src/app.ts", NOW - 10 * MIN));
        let s2 = s.clone();
        let a = status::assess(&s2, &facts(vec![("audit", also), ("build", built)]), &th);
        let audit = of(&a, "audit");
        assert!(matches!(&audit.signals[0], Signal::Repeating { count: 3, .. }), "{:?}", audit.signals);
        assert!(audit.signals.iter().any(|x| matches!(x, Signal::Overlap { task, .. } if task == "build")));
        let looped = a.attention.iter().find(|x| x.text.contains("repeats a failing command")).unwrap();
        assert_eq!((looped.severity, looped.basis), (Severity::NoProgress, Basis::Inference));
        assert!(looped.text.contains("`npm test` failed 3 times in a row (exit code 1)"), "{}", looped.text);
        let overlap: Vec<&status::Attention> =
            a.attention.iter().filter(|x| x.text.contains("both changed")).collect();
        assert_eq!(overlap.len(), 1, "named once per pair");
        assert_eq!(overlap[0].basis, Basis::Inference);
        let budget = a.attention.iter().find(|x| x.task.is_none()).unwrap();
        assert_eq!(budget.text, "The token limit is 85% used: 8,500 of 10,000 tokens measured.");
        // Ordered: no-progress before warnings.
        let severities: Vec<Severity> = a.attention.iter().map(|x| x.severity).collect();
        let mut sorted = severities.clone();
        sorted.sort();
        assert_eq!(severities, sorted);
    }

    #[test]
    fn the_section_labels_every_line_stays_in_budget_and_never_invents_figures() {
        let th = Thresholds::default();
        let mut s = team();
        working(&mut s, "build", "coder");
        let mut f = facts(vec![(
            "build",
            live(
                vec![
                    cmd("cargo test", CallOutcome::Running, None, NOW - 25 * MIN),
                    fail("cargo fmt --check", NOW - 30 * MIN),
                ],
                NOW - 25 * MIN,
            ),
        )]);
        let mut codex = crate::usage::Totals::default();
        codex.add(&crate::usage::Turn {
            ended: crate::usage::Ended::Completed,
            tokens: None,
            cost_usd: None,
            retry: false,
            requests: None,
        });
        f.usage.insert("analyst".into(), codex);
        let audit = s.tasks.iter_mut().find(|t| t.key == "audit").unwrap();
        audit.state = TaskState::Reported;
        audit.last_turn = Some(digest::TurnEnd::Reported);
        let a = status::assess(&s, &f, &th);
        let scope = s.tasks.iter().map(|t| t.key.clone()).collect();
        let text = status::render(&a, &s, &scope, &f.usage);
        assert!(text.contains("## Team status"), "{text}");
        assert!(text.contains("Needs attention: nothing Switchyard can see."), "{text}");
        assert!(text.contains("build running `cargo test` since"), "{text}");
        assert!(text.contains("(2 commands in its last turn, 1 failed)"), "{text}");
        let mut failed_edit = edit("src/x.rs", NOW - 40 * MIN);
        failed_edit.outcome = CallOutcome::Failed;
        let mut g = f.clone();
        g.work.get_mut("build").unwrap().calls.push(failed_edit);
        let all = s.tasks.iter().map(|t| t.key.clone()).collect();
        let text = status::render(&status::assess(&s, &g, &th), &s, &all, &g.usage);
        assert!(
            text.contains("(2 commands in its last turn, 1 failed)"),
            "a failed edit is not a failed command: {text}"
        );
        assert!(text.contains("audit reported — its claims are unverified until you check them"), "{text}");
        assert!(
            text.contains("analyst (codex): ")
                && text.contains("tokens unavailable (1 turn(s) reported no counts)"),
            "{text}"
        );
        assert!(text.contains("no turns recorded"), "the coder has no account yet: {text}");
        assert!(!text.contains('%'), "no percentages without a limit: {text}");
        assert!(text.len() <= status::STATUS_BUDGET + 64, "{}", text.len());
        // A long section is cut and says so.
        let mut big = team();
        for i in 0..80 {
            big.agents.push(specialist(&format!("m{i}"), "codex"));
            big.tasks.push(work(&format!("t{i}"), &format!("m{i}"), &["build"]));
        }
        let a = status::assess(&big, &facts(vec![]), &th);
        let scope = big.tasks.iter().map(|t| t.key.clone()).collect();
        let text = status::render(&a, &big, &scope, &BTreeMap::new());
        assert!(text.len() <= status::STATUS_BUDGET + 64, "{}", text.len());
        assert!(text.contains("more line(s) omitted for length"), "{text}");
    }
}

/// ADR 0055: supervised intervention.
mod interventions {
    use super::*;
    use crate::organization::intervene::{Kind, Request, Requester, Signal, Status};

    const TWO: &str = r#"{"summary": "Two implementers",
      "agents": [{"key": "impl", "title": "Implementation specialist", "kind": "specialist",
        "responsibility": "Implement the greeting", "scope": ["src"], "capabilities": ["coding"]},
        {"key": "backup", "title": "Backup implementer", "kind": "specialist",
        "responsibility": "Implement when asked", "scope": ["src"], "capabilities": ["coding"]}],
      "tasks": [{"key": "greet", "title": "Implement the greeting", "work": "implementation", "owner": "impl",
        "acceptance": ["Greets in Estonian"]}]}"#;

    fn req(kind: Kind, by: Requester, condition: Option<&str>) -> Input {
        Input::Intervene {
            request: Request {
                kind,
                task: "greet".into(),
                to: None,
                reason: "the reason".into(),
                evidence: vec!["`pytest` failed 3 times with exit code 1".into()],
                condition: condition.map(str::to_owned),
                by,
            },
            now_ms: T0 + 5,
        }
    }

    fn core(signal: Signal) -> Requester {
        Requester::Core { signal }
    }

    fn only(s: &OrgState) -> &intervene::Intervention {
        assert_eq!(s.interventions.len(), 1, "{:?}", s.interventions);
        &s.interventions[0]
    }

    fn interrupting(s: &OrgState) -> bool {
        matches!(s.activity, Activity::Working { interrupting: true, .. })
    }

    fn interrupted(s: &OrgState) -> Decision {
        worked(s, "greet", WorkerOutcome::Interrupted { reason: "interrupted".into() }, Evidence::default())
    }

    #[test]
    fn a_repeating_failing_command_interrupts_once_by_itself_and_settles_when_the_turn_ends() {
        let s = supervise(&started(), LEAD, PLAN).state;
        let input = req(Kind::Interrupt, core(Signal::Repeating), Some("repeating:a1"));
        let d = decide(&s, &input).unwrap();
        assert_eq!(d.action, Action::Interrupt { task: "greet".into(), intervention: Some(1) });
        let i = only(&d.state);
        assert_eq!(i.status, Status::Approved);
        assert!(i.decided_by.as_deref().unwrap().contains("automatic"), "{i:?}");
        assert!(i.consequences.contains("stay in the workspace"), "{}", i.consequences);
        assert!(d.changes.contains(&Change::Intervention { id: 1 }));
        assert!(interrupting(&d.state));
        // The same condition again (the next watchdog pass): nothing new.
        let again = decide(&d.state, &input).unwrap();
        assert_eq!((again.action, again.state.interventions.len()), (Action::None, 1));
        // The turn ends: executed, and the lead reviews the interrupted work with the reason.
        let d = interrupted(&d.state);
        let i = only(&d.state);
        assert_eq!(i.status, Status::Executed);
        assert!(i.outcome.as_deref().unwrap().contains("ended"), "{i:?}");
        let Action::Supervise { checkpoint } = &d.action else { panic!("{:?}", d.action) };
        assert!(checkpoint.items.iter().any(
            |c| matches!(c, CheckpointItem::Observed { text, .. } if text.contains("Switchyard interrupted"))
        ));
    }

    #[test]
    fn a_long_command_or_a_stall_is_only_proposed_and_the_user_decides() {
        let s = supervise(&started(), LEAD, PLAN).state;
        for signal in [Signal::LongCommand, Signal::Stalled] {
            let d = decide(&s, &req(Kind::Interrupt, core(signal), Some("long:a1"))).unwrap();
            assert_eq!(d.action, Action::None, "a long command is never interrupted for its duration alone");
            assert_eq!(only(&d.state).status, Status::AwaitingApproval);
            assert!(!interrupting(&d.state));
            assert!(d.context.iter().any(|c| c.status == ContextStatus::Proposal));
        }
        let proposed =
            decide(&s, &req(Kind::Interrupt, core(Signal::LongCommand), Some("long:a1"))).unwrap().state;
        // Approved: the turn is interrupted.
        let d =
            decide(&proposed, &Input::DecideIntervention { id: 1, approve: true, now_ms: T0 + 9 }).unwrap();
        assert_eq!(d.action, Action::Interrupt { task: "greet".into(), intervention: Some(1) });
        assert_eq!(only(&d.state).decided_by.as_deref(), Some("the user"));
        // Approving twice is the same decision; declining it now is refused.
        let twice =
            decide(&d.state, &Input::DecideIntervention { id: 1, approve: true, now_ms: T0 + 10 }).unwrap();
        assert_eq!(twice.action, Action::None);
        assert!(
            decide(&d.state, &Input::DecideIntervention { id: 1, approve: false, now_ms: T0 + 10 }).is_err()
        );
        // Declined: nothing happens, and the same condition is not proposed again.
        let d =
            decide(&proposed, &Input::DecideIntervention { id: 1, approve: false, now_ms: T0 + 9 }).unwrap();
        assert_eq!((d.action.clone(), only(&d.state).status), (Action::None, Status::Rejected));
        let again =
            decide(&d.state, &req(Kind::Interrupt, core(Signal::LongCommand), Some("long:a1"))).unwrap();
        assert_eq!(again.state.interventions.len(), 1);
    }

    #[test]
    fn a_turn_that_ends_first_withdraws_the_proposal_and_a_late_approval_does_nothing() {
        let s = supervise(&started(), LEAD, PLAN).state;
        let s = decide(&s, &req(Kind::Interrupt, core(Signal::Stalled), Some("silent:a1"))).unwrap().state;
        let d = worked(&s, "greet", delivered("done after all"), Evidence::default());
        let i = only(&d.state);
        assert_eq!(i.status, Status::Withdrawn);
        assert!(i.outcome.as_deref().unwrap().contains("before a decision"), "{i:?}");
        assert!(d.changes.contains(&Change::Intervention { id: 1 }));
        let late = decide(&d.state, &Input::DecideIntervention { id: 1, approve: true, now_ms: T0 + 9 });
        assert!(late.is_err(), "a withdrawn proposal cannot be approved");
        // An approved interrupt whose turn ended before Core reached it is still settled.
        let s = supervise(&started(), LEAD, PLAN).state;
        let s = decide(&s, &req(Kind::Interrupt, Requester::User, None)).unwrap().state;
        let d = worked(&s, "greet", delivered("finished first"), Evidence::default());
        assert_eq!(only(&d.state).status, Status::Executed);
        // The user's interrupt of a turn that is not running is refused with the reason.
        let err = decide(&d.state, &req(Kind::Interrupt, Requester::User, None)).unwrap_err();
        assert!(err.to_string().contains("no running turn"), "{err}");
    }

    #[test]
    fn an_agents_request_is_never_an_authorization() {
        let s = supervise(&started(), LEAD, PLAN).state;
        let s =
            worked(&s, "greet", WorkerOutcome::Failed { reason: "no report".into() }, Evidence::default())
                .state;
        let s =
            worked(&s, "greet", WorkerOutcome::Failed { reason: "again".into() }, Evidence::default()).state;
        assert_eq!(s.task("greet").unwrap().state, TaskState::Reported);
        // The lead asks to cancel through an intervention: refused (it has its own verdict).
        let d = supervise(
            &s,
            LEAD,
            r#"{"summary": "s", "interventions": [{"kind": "cancel", "task": "greet", "reason": "r"}]}"#,
        );
        assert!(d.changes.iter().any(|c| matches!(c, Change::DirectiveRejected { .. })), "{:?}", d.changes);
        assert!(d.state.interventions.is_empty());
        // A retry it asks for waits for the user; nothing runs.
        let d = supervise(
            &s,
            LEAD,
            r#"{"summary": "Try again", "interventions": [{"kind": "retry", "task": "greet",
              "reason": "the API was down", "evidence": "two failed turns"}]}"#,
        );
        let i = only(&d.state);
        assert_eq!(
            (i.status, i.requested_by.clone()),
            (Status::AwaitingApproval, Requester::Supervisor { agent: LEAD.into() })
        );
        assert_eq!(d.state.task("greet").unwrap().state, TaskState::Reported);
        assert!(!matches!(d.action, Action::Work { .. }));
        assert_eq!(d.state.status, OrgStatus::Waiting);
        assert!(
            d.state.reason.as_deref().unwrap().contains("wait for your decision"),
            "{:?}",
            d.state.reason
        );
        // Switchyard never cancels or retries by itself.
        assert!(decide(&s, &req(Kind::Cancel, core(Signal::Repeating), None)).is_err());
        assert!(decide(&s, &req(Kind::Retry, core(Signal::Stalled), None)).is_err());
    }

    #[test]
    fn an_approved_retry_runs_the_task_once_more_and_is_bounded() {
        let s = supervise(&started(), LEAD, PLAN).state;
        let s =
            worked(&s, "greet", WorkerOutcome::Failed { reason: "no report".into() }, Evidence::default())
                .state;
        let mut s =
            worked(&s, "greet", WorkerOutcome::Failed { reason: "again".into() }, Evidence::default()).state;
        s.unavailable.insert(
            "claude_code".into(),
            Outage { reason: "an outage".into(), since_ms: T0, until_ms: None },
        );
        let retry = r#"{"summary": "Try again", "interventions": [{"kind": "retry", "task": "greet",
              "reason": "the API was down"}]}"#;
        let failed_twice = s.clone();
        let mut failed_twice_known = s.clone();
        failed_twice_known.unavailable.clear();
        let s = supervise(&s, LEAD, retry).state;
        assert!(only(&s).consequences.contains("is out is cleared"), "{}", only(&s).consequences);
        let d = decide(&s, &Input::DecideIntervention { id: 1, approve: true, now_ms: T0 + 9 }).unwrap();
        let i = only(&d.state);
        assert_eq!(i.status, Status::Executed);
        assert!(i.outcome.as_deref().unwrap().contains("ready to run again"), "{i:?}");
        assert!(d.state.unavailable.is_empty(), "the provider's out mark is lifted");
        // The team waited only for this decision: it continues and runs the task.
        assert_eq!(d.state.status, OrgStatus::Running);
        assert!(d.changes.contains(&Change::Resumed));
        let Action::Work { task, instructions, .. } = &d.action else { panic!("{:?}", d.action) };
        assert_eq!(task, "greet");
        assert!(instructions.iter().any(|i| i.contains("approved another attempt")), "{instructions:?}");
        // At most MAX_RETRIES_PER_TASK per task.
        let mut s = failed_twice;
        s.task_mut("greet").unwrap().retries = intervene::MAX_RETRIES_PER_TASK;
        let d = supervise(&s, LEAD, retry);
        assert!(d.state.interventions.is_empty());
        assert!(
            !d.changes.iter().any(|c| matches!(c, Change::DirectiveRejected { .. })),
            "only the request is dropped"
        );
        assert!(
            d.context.iter().any(|c| c.source == "core"
                && c.text.contains("did not pass on")
                && c.text.contains("the limit")),
            "{:?}",
            d.context
        );
        // A known reset time is not lifted by a retry (ADR 0049 still holds).
        let mut s = failed_twice_known;
        s.unavailable.insert(
            "claude_code".into(),
            Outage { reason: "a usage limit".into(), since_ms: T0, until_ms: Some(T0 + 3_600_000) },
        );
        let s = supervise(&s, LEAD, retry).state;
        let d = decide(&s, &Input::DecideIntervention { id: 1, approve: true, now_ms: T0 + 9 }).unwrap();
        assert!(d.state.unavailable.contains_key("claude_code"));
    }

    /// The reviewer's scenario: a proposed interrupt for a turn that failed and
    /// was retried at once is withdrawn; it never applies to the new turn.
    #[test]
    fn a_new_turn_of_the_same_task_never_inherits_an_interrupt() {
        let s = supervise(&started(), LEAD, PLAN).state;
        let proposed =
            decide(&s, &req(Kind::Interrupt, core(Signal::LongCommand), Some("long:a1"))).unwrap().state;
        let d = worked(
            &proposed,
            "greet",
            WorkerOutcome::Failed { reason: "no report".into() },
            Evidence::default(),
        );
        assert!(matches!(d.action, Action::Work { .. }), "retried at once: {:?}", d.action);
        assert_eq!(only(&d.state).status, Status::Withdrawn);
        // An approved interrupt whose turn failed first is settled with it
        // (the reviewer gets the interrupted work); nothing is left open.
        let approved = decide(&s, &req(Kind::Interrupt, Requester::User, None)).unwrap().state;
        let d = worked(
            &approved,
            "greet",
            WorkerOutcome::Failed { reason: "no report".into() },
            Evidence::default(),
        );
        assert_eq!(only(&d.state).status, Status::Executed);
        assert!(matches!(d.action, Action::Supervise { .. }), "{:?}", d.action);
    }

    /// The user asking for what Switchyard proposed is their approval of it.
    #[test]
    fn the_users_own_request_approves_a_matching_proposal() {
        let s = supervise(&started(), LEAD, PLAN).state;
        let s = decide(&s, &req(Kind::Interrupt, core(Signal::Stalled), Some("silent:a1"))).unwrap().state;
        let d = decide(&s, &req(Kind::Interrupt, Requester::User, None)).unwrap();
        assert_eq!(d.action, Action::Interrupt { task: "greet".into(), intervention: Some(1) });
        let i = only(&d.state);
        assert_eq!((i.status, i.decided_by.as_deref()), (Status::Approved, Some("the user")));
    }

    /// A user's retry of reported work removes its pending review, so the
    /// supervisor's verdict cannot fail its directive; work the supervisor is
    /// reviewing right now is refused.
    #[test]
    fn an_intervention_on_reported_work_replaces_its_pending_review() {
        let s = supervise(&started(), LEAD, PLAN).state;
        let s =
            worked(&s, "greet", WorkerOutcome::Failed { reason: "no report".into() }, Evidence::default())
                .state;
        let reviewing =
            worked(&s, "greet", WorkerOutcome::Failed { reason: "again".into() }, Evidence::default()).state;
        let err = decide(&reviewing, &req(Kind::Retry, Requester::User, None)).unwrap_err();
        assert!(err.to_string().contains("being reviewed"), "{err}");
        // The review is queued (the lead is not running yet): the retry replaces it.
        let mut queued = reviewing.clone();
        let Activity::Supervising { checkpoint } = queued.activity.clone() else { panic!() };
        queued.activity = Activity::Idle;
        queued.queue.push(checkpoint);
        queued.status = OrgStatus::Paused;
        let d = decide(&queued, &req(Kind::Retry, Requester::User, None)).unwrap();
        let items: Vec<&CheckpointItem> = d.state.queue.iter().flat_map(|c| &c.items).collect();
        assert!(!items.iter().any(|i| matches!(i, CheckpointItem::Reported { .. })), "{items:?}");
        assert!(d.context.iter().any(|c| c.source == "user" && c.text.contains("approved a retry")));
    }

    #[test]
    fn the_users_cancel_and_reassign_wait_for_the_turn_and_keep_the_history() {
        let s = supervise(&started(), LEAD, TWO).state;
        let mut cancel = req(Kind::Cancel, Requester::User, None);
        let err = decide(&s, &cancel).unwrap_err();
        assert!(err.to_string().contains("interrupt the turn first"), "{err}");
        // Interrupt (twice: one record), then the turn ends.
        let d = decide(&s, &req(Kind::Interrupt, Requester::User, None)).unwrap();
        let twice = decide(&d.state, &req(Kind::Interrupt, Requester::User, None)).unwrap();
        assert_eq!(
            (twice.action, twice.state.interventions.len()),
            (Action::None, 1),
            "a repeat is no new action"
        );
        let s = interrupted(&d.state).state;
        // The lead reviews it and asks the user; then the user acts.
        let s =
            supervise(&s, LEAD, r#"{"summary": "Asking", "escalate": {"to": "user", "question": "Next?"}}"#)
                .state;
        // Reassign keeps the task (its key, M6 task and history), only its owner changes.
        let Input::Intervene { request, now_ms } = &mut cancel else { unreachable!() };
        let mut reassign = request.clone();
        reassign.kind = Kind::Reassign;
        reassign.to = Some("backup".into());
        let before = s.task("greet").unwrap().clone();
        let d = decide(&s, &Input::Intervene { request: reassign, now_ms: *now_ms }).unwrap();
        let after = d.state.task("greet").unwrap();
        assert_eq!((after.owner.as_str(), after.task_id), ("backup", before.task_id));
        assert_eq!(d.state.interventions.last().unwrap().status, Status::Executed);
        // Cancel: closed, its M6 task cancelled by Core.
        let d = decide(&d.state, &cancel).unwrap();
        assert_eq!(d.state.task("greet").unwrap().state, TaskState::Cancelled);
        assert!(d.closed_tasks.contains(&("greet".into(), false)));
        assert!(d.context.iter().any(|c| c.source == "user" && c.text.contains("cancelled")));
    }

    /// S6: the member table's options are exactly what `request` would do now.
    #[test]
    fn the_users_options_match_what_a_request_would_do() {
        use crate::organization::intervene::user_options;
        let refused = |s: &OrgState, k: Kind| -> Option<String> {
            user_options(s, "greet").0.into_iter().find(|o| o.kind == k).unwrap().refused
        };
        // Working: only interrupt; the others say why.
        let s = supervise(&started(), LEAD, TWO).state;
        assert_eq!(refused(&s, Kind::Interrupt), None);
        for k in [Kind::Retry, Kind::Cancel, Kind::Reassign] {
            assert!(refused(&s, k).unwrap().contains("being worked on"), "{k:?}");
            assert!(decide(&s, &req(k, Requester::User, None)).is_err() || k == Kind::Reassign);
        }
        assert!(user_options(&s, "greet").1.is_empty());
        // Being interrupted: not twice.
        let d = decide(&s, &req(Kind::Interrupt, Requester::User, None)).unwrap();
        assert!(refused(&d.state, Kind::Interrupt).unwrap().contains("already being interrupted"));
        // The turn ended and the lead asks the user: retry, cancel, reassign to the backup only.
        let s = interrupted(&d.state).state;
        let s =
            supervise(&s, LEAD, r#"{"summary": "Asking", "escalate": {"to": "user", "question": "Next?"}}"#)
                .state;
        assert!(refused(&s, Kind::Interrupt).unwrap().contains("no running turn"));
        let (options, to) = user_options(&s, "greet");
        assert_eq!(to, vec!["backup".to_owned()]);
        let ok: Vec<Kind> = options.iter().filter(|o| o.refused.is_none()).map(|o| o.kind).collect();
        let state = s.task("greet").unwrap().state;
        for k in [Kind::Retry, Kind::Cancel] {
            assert_eq!(
                ok.contains(&k),
                decide(&s, &req(k, Requester::User, None)).is_ok(),
                "{k:?} in state {state:?}"
            );
        }
        // Cancelled: nothing is offered, each with the reason.
        let s = decide(&s, &req(Kind::Cancel, Requester::User, None)).unwrap().state;
        let (options, to) = user_options(&s, "greet");
        assert!(to.is_empty());
        assert!(
            options.iter().all(|o| o.refused.as_deref().is_some_and(|r| r.contains("cancelled"))),
            "{options:?}"
        );
        // The objective itself is never offered.
        assert!(user_options(&s, "objective").0.iter().all(|o| o.refused.is_some()));
    }

    #[test]
    fn a_failed_interrupt_is_recorded_and_can_be_asked_again() {
        let s = supervise(&started(), LEAD, PLAN).state;
        let s = decide(&s, &req(Kind::Interrupt, Requester::User, None)).unwrap().state;
        let d =
            decide(&s, &Input::InterventionFailed { id: 1, error: "the agent did not stop".into() }).unwrap();
        let i = only(&d.state);
        assert_eq!(i.status, Status::Failed);
        assert!(i.outcome.as_deref().unwrap().contains("did not stop"));
        assert!(!interrupting(&d.state), "the turn still runs and can be interrupted again");
        let d = decide(&d.state, &req(Kind::Interrupt, Requester::User, None)).unwrap();
        assert_eq!(d.action, Action::Interrupt { task: "greet".into(), intervention: Some(2) });
    }

    #[test]
    fn interventions_survive_a_restart_and_a_stopped_team_withdraws_open_ones() {
        let s = supervise(&started(), LEAD, PLAN).state;
        let s =
            decide(&s, &req(Kind::Interrupt, core(Signal::LongCommand), Some("long:a1:5"))).unwrap().state;
        let stored = serde_json::to_value(&s).unwrap();
        let restored: OrgState = serde_json::from_value(stored).unwrap();
        assert_eq!(restored, s);
        // A restart interrupts the running turn: the proposal for it is withdrawn.
        let d = decide(&restored, &Input::Interrupted { reason: "Core restarted".into() }).unwrap();
        if d_action(&d.state).is_none() {
            assert_eq!(only(&d.state).status, Status::Withdrawn);
        }
        let d = decide(&restored, &Input::Cancel { reason: "stopped".into() }).unwrap();
        assert_eq!(only(&d.state).status, Status::Withdrawn);
        // An older state without interventions still loads.
        let mut old = serde_json::to_value(started()).unwrap();
        old.as_object_mut().unwrap().remove("interventions");
        old.as_object_mut().unwrap().remove("intervention_seq");
        assert!(serde_json::from_value::<OrgState>(old).unwrap().interventions.is_empty());
    }

    /// ADR 0058: pausing marks the running work turn as being interrupted
    /// (Core stops it); the interrupted turn goes to its supervisor, the team
    /// stays paused, and Resume asks the supervisor instead of rerunning it.
    #[test]
    fn pause_interrupts_the_running_turn_and_resume_hands_it_to_the_lead() {
        let s = supervise(&started(), LEAD, PLAN).state;
        let s = decide(&s, &req(Kind::Interrupt, core(Signal::Stalled), Some("silent:a1"))).unwrap().state;
        let paused = decide(&s, &Input::Pause).unwrap();
        assert_eq!(paused.state.status, OrgStatus::Paused);
        assert_eq!(paused.state.reason.as_deref(), Some(PAUSED_REASON));
        assert!(matches!(&paused.state.activity, Activity::Working { interrupting: true, .. }));
        assert_eq!(paused.action, Action::None, "Core stops the team's sessions itself");
        // The cancelled assignment comes back as an interrupted turn.
        let ended = decide(
            &paused.state,
            &Input::Worked {
                task: "greet".into(),
                outcome: WorkerOutcome::Interrupted { reason: "paused by the user".into() },
                evidence: Evidence::default(),
                report_incomplete: false,
                now_ms: T0 + 2,
            },
        )
        .unwrap();
        assert_eq!(ended.state.status, OrgStatus::Paused, "still paused");
        assert_eq!(ended.action, Action::None, "nothing starts while paused");
        assert_eq!(ended.state.activity, Activity::Idle);
        assert_eq!(ended.state.task("greet").unwrap().state, TaskState::Reported, "not Ready: no rerun");
        let resumed = decide(&ended.state, &Input::Resume { now_ms: T0 + 3 }).unwrap();
        assert_eq!(resumed.state.status, OrgStatus::Running);
        assert!(
            matches!(&resumed.action, Action::Supervise { checkpoint } if checkpoint.supervisor == LEAD),
            "the lead decides: {:?}",
            resumed.action
        );
        // Pausing twice changes nothing.
        let again = decide(&paused.state, &Input::Pause).unwrap();
        assert!(again.changes.is_empty());
    }

    /// ADR 0058: an interrupted supervision turn or a restart keeps a paused
    /// team paused; the checkpoint is asked again on Resume.
    #[test]
    fn interruptions_while_paused_keep_the_team_paused() {
        let s = started();
        assert!(matches!(s.activity, Activity::Supervising { .. }));
        let paused = decide(&s, &Input::Pause).unwrap().state;
        let after =
            decide(&paused, &Input::Interrupted { reason: "the supervision turn was interrupted".into() })
                .unwrap()
                .state;
        assert_eq!((after.status, &after.activity), (OrgStatus::Paused, &Activity::Idle));
        assert_eq!(after.queue.len(), s.queue.len() + 1, "the checkpoint is kept");
        let resumed = decide(&after, &Input::Resume { now_ms: T0 + 3 }).unwrap();
        assert!(matches!(resumed.action, Action::Supervise { .. }));
        // A restart while a member worked: handed to the lead, still paused.
        let working = supervise(&started(), LEAD, PLAN).state;
        let paused = decide(&working, &Input::Pause).unwrap().state;
        let restarted =
            decide(&paused, &Input::Interrupted { reason: "Core restarted while a turn was running".into() })
                .unwrap()
                .state;
        assert_eq!(restarted.status, OrgStatus::Paused);
        assert_eq!(restarted.task("greet").unwrap().state, TaskState::Reported);
        // A team waiting for a provider can be paused too; a pause clears the timed wait.
        let mut waiting = working.clone();
        waiting.activity = Activity::Idle;
        waiting.status = OrgStatus::Waiting;
        waiting.resume_at_ms = Some(T0 + 100);
        let p = decide(&waiting, &Input::Pause).unwrap().state;
        assert_eq!((p.status, p.resume_at_ms), (OrgStatus::Paused, None));
        let tick = decide(&p, &Input::Tick { now_ms: T0 + 200 }).unwrap();
        assert_eq!(tick.state.status, OrgStatus::Paused, "the timed wait no longer resumes it");
        let auto = decide(&p, &Input::ResumeWaiting { now_ms: T0 + 200 }).unwrap();
        assert_eq!(auto.state.status, OrgStatus::Paused, "an automatic resume never lifts a pause");
        let auto = decide(&waiting, &Input::ResumeWaiting { now_ms: T0 + 200 }).unwrap();
        let manual = decide(&waiting, &Input::Resume { now_ms: T0 + 200 }).unwrap();
        assert_eq!(auto.state, manual.state, "on a waiting team it is a Resume");
    }
}

fn measured(tokens: u64, cost: Option<f64>) -> crate::usage::Totals {
    use crate::usage::{Ended, Tokens, Totals, Turn};
    let mut t = Totals::default();
    t.add(&Turn {
        ended: Ended::Completed,
        tokens: Some(Tokens { total_tokens: tokens, ..Tokens::default() }),
        cost_usd: cost,
        retry: false,
        requests: None,
    });
    t
}

/// A planned team, idle, with the given budget and measured usage.
fn budgeted(max_tokens: u64, used: u64) -> OrgState {
    let mut s = supervise(&started(), LEAD, PLAN).state;
    s.activity = Activity::Idle;
    s.queue.clear();
    s.enqueue(LEAD, ROOT, CheckpointItem::Plan);
    s.limits.max_tokens = Some(max_tokens);
    s.limits.max_cost_usd = Some(25.0);
    s.set_usage(measured(used, Some(1.0)));
    s
}

fn set_budget(s: &OrgState, tokens: Option<u64>, cost: Option<f64>, rev: u32) -> Result<Decision, OrgError> {
    decide(
        s,
        &Input::SetBudget { max_cost_usd: cost, max_tokens: tokens, expected_revision: rev, now_ms: T0 + 9 },
    )
}

/// ADR 0057: a new team gets the default budget unless the project set one.
#[test]
fn new_teams_get_the_default_budget_and_keep_a_projects_own() {
    let l = Limits::default().with_default_budget();
    assert_eq!((l.max_cost_usd, l.max_tokens), (Some(DEFAULT_MAX_COST_USD), Some(DEFAULT_MAX_TOKENS)));
    assert_eq!((DEFAULT_MAX_COST_USD, DEFAULT_MAX_TOKENS, BUDGET_WARN_PERCENT), (25.0, 10_000_000, 80));
    let own = Limits { max_tokens: Some(150), ..Limits::default() }.with_default_budget();
    assert_eq!((own.max_cost_usd, own.max_tokens), (Some(25.0), Some(150)));
}

/// At 80% the lead and the user are warned once per budget revision; at 100%
/// no new work starts, and Resume does not lift it.
#[test]
fn the_budget_warns_once_at_80_percent_and_stops_new_work_at_100() {
    let s = budgeted(1_000, 790);
    let d = decide(&s, &Input::Tick { now_ms: T0 + 5 }).unwrap();
    assert!(!d.changes.iter().any(|c| matches!(c, Change::BudgetWarning { .. })), "79%");
    let mut s = d.state;
    s.set_usage(measured(800, Some(1.0)));
    let d = decide(&s, &Input::Tick { now_ms: T0 + 6 }).unwrap();
    let warnings: Vec<_> = d
        .changes
        .iter()
        .filter_map(|c| match c {
            Change::BudgetWarning { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        warnings,
        vec![
            "The team has used 80% of its token budget. At 100% it stops until you raise the budget."
                .to_owned()
        ]
    );
    assert_eq!(d.state.budget_warned, Some(0));
    let again = decide(&d.state, &Input::Tick { now_ms: T0 + 7 }).unwrap();
    assert!(!again.changes.iter().any(|c| matches!(c, Change::BudgetWarning { .. })), "once per revision");

    let mut s = again.state;
    s.activity = Activity::Idle;
    s.enqueue(LEAD, ROOT, CheckpointItem::Plan);
    s.set_usage(measured(1_000, Some(1.0)));
    let d = decide(&s, &Input::Tick { now_ms: T0 + 8 }).unwrap();
    assert_eq!(d.state.status, OrgStatus::Waiting);
    assert_eq!(d.action, Action::None, "no turn starts at a spent budget");
    assert!(d.state.reason.as_deref().unwrap().contains("Raise this team's budget to continue."));
    // Resume is not a raise.
    let r = decide(&d.state, &Input::Resume { now_ms: T0 + 9 }).unwrap();
    assert_eq!(r.state.status, OrgStatus::Waiting, "{:?}", r.state.reason);
    assert_eq!(r.state.limits.max_tokens, Some(1_000));
}

/// Only the user's explicit raise, against the revision they saw, changes a
/// team's budget; the team then continues.
#[test]
fn only_an_explicit_raise_on_the_current_revision_changes_the_budget() {
    let mut s = budgeted(1_000, 1_000);
    s = decide(&s, &Input::Tick { now_ms: T0 + 5 }).unwrap().state;
    assert_eq!(s.status, OrgStatus::Waiting);

    let stale = set_budget(&s, Some(5_000), None, 1).unwrap_err();
    assert!(matches!(&stale, OrgError::Refused(m) if m.contains("revision 0 now, not 1")), "{stale:?}");
    assert!(matches!(set_budget(&s, None, None, 0), Err(OrgError::Refused(_))));
    assert!(matches!(set_budget(&s, Some(0), None, 0), Err(OrgError::Refused(_))));
    assert!(matches!(set_budget(&s, None, Some(-1.0), 0), Err(OrgError::Refused(_))));
    assert!(matches!(set_budget(&s, None, Some(f64::NAN), 0), Err(OrgError::Refused(_))));

    // A raise that is still spent records the change and keeps waiting.
    let d = set_budget(&s, Some(1_000), Some(30.0), 0).unwrap();
    assert_eq!(d.state.status, OrgStatus::Waiting);
    assert_eq!(d.state.budget_revision, 1);

    let d = set_budget(&d.state, Some(5_000), None, 1).unwrap();
    assert_eq!(
        d.changes[0],
        Change::BudgetChanged {
            before: Budget { max_cost_usd: Some(30.0), max_tokens: Some(1_000) },
            after: Budget { max_cost_usd: Some(30.0), max_tokens: Some(5_000) },
            revision: 2,
        }
    );
    assert!(d.changes.contains(&Change::Resumed));
    assert_eq!((d.state.status, d.state.reason.clone()), (OrgStatus::Running, None));
    assert!(matches!(d.action, Action::Supervise { .. }), "the lead's turn starts: {:?}", d.action);
    // 20% of the new budget: no warning, and a later 80% warns for the new revision.
    let mut s = d.state;
    s.activity = Activity::Idle;
    s.set_usage(measured(4_000, Some(1.0)));
    let w = decide(&s, &Input::Tick { now_ms: T0 + 10 }).unwrap();
    assert_eq!(w.state.budget_warned, Some(2));

    let mut done = w.state;
    done.status = OrgStatus::Cancelled;
    assert!(matches!(set_budget(&done, Some(9_000), None, 2), Err(OrgError::NotAllowed(_))));
}

/// No silent reset: a project settings change reaches a running team's other
/// limits but never its budget, and a project without a budget removes none.
#[test]
fn project_limit_changes_never_touch_a_running_teams_budget() {
    let s = budgeted(1_000, 1_000);
    let s = decide(&s, &Input::Tick { now_ms: T0 + 5 }).unwrap().state;
    let project = Limits { max_tokens: Some(50_000), max_cost_usd: None, max_agents: 9, ..Limits::default() };
    let d = decide(&s, &Input::SetLimits(project)).unwrap();
    assert_eq!(d.state.limits.max_agents, 9);
    assert_eq!(d.state.budget(), Budget { max_cost_usd: Some(25.0), max_tokens: Some(1_000) });
    assert_eq!((d.state.budget_revision, d.state.status), (0, OrgStatus::Waiting));
    assert!(d.changes.is_empty(), "{:?}", d.changes);
}

/// An agent cannot change a budget: budget fields in a directive are not
/// part of it, and the lead is told they were ignored.
#[test]
fn a_directive_cannot_change_the_budget() {
    let s = budgeted(1_000, 100);
    let json = r#"{"summary": "Need more room", "max_tokens": 99999999, "budget": {"max_cost_usd": 500}}"#;
    let dir = directive(json);
    assert_eq!(dir.unexpected_fields, vec!["budget", "max_tokens"]);
    let d = supervise(&s, LEAD, json);
    assert_eq!(d.state.budget(), s.budget());
    assert_eq!(d.state.budget_revision, 0);
    assert!(!d.changes.iter().any(|c| matches!(c, Change::BudgetChanged { .. })));
}

// --- A rejected directive reaches the next (fresh) supervision turn -------------

/// The real-run case (2026-12-07): a plan whose context entry is a finding marked `decided`.
const PLAN_WITH_SUPERSEDED_FINDING: &str = r#"{"summary": "One implementer is enough",
  "agents": [{"key": "impl", "title": "Implementation specialist", "kind": "specialist",
    "responsibility": "Implement the greeting", "scope": ["src"], "capabilities": ["coding"]}],
  "tasks": [{"key": "greet", "title": "Implement the greeting", "work": "implementation", "owner": "impl",
    "acceptance": ["Greets in Estonian"]}],
  "context": [{"kind": "finding", "text": "Clippy is clean on the whole workspace", "status": "superseded"}]}"#;

/// What Core does with a supervisor's reply: parse it, and keep the block for a rejection.
fn reply(state: &OrgState, text: &str) -> Decision {
    let directive = parse_reply(text, false).map_err(|e| e.to_string());
    let block = directive.is_err().then(|| directive_block(text).map(str::to_owned)).flatten();
    decide(
        state,
        &Input::Supervised {
            agent: LEAD.into(),
            directive,
            block,
            selections: BTreeMap::new(),
            new_ids: BTreeMap::new(),
            now_ms: T0 + 1,
        },
    )
    .unwrap()
}

fn org_block(json: &str) -> String {
    format!("I reviewed the work.\n\n```switchyard-org\n{json}\n```\n")
}

#[test]
fn a_rejected_directive_and_its_error_reach_the_next_fresh_turn_and_nothing_is_applied() {
    let before = started();
    let d = reply(&before, &org_block(PLAN_WITH_SUPERSEDED_FINDING));
    // Rejected as a whole: nothing in it exists.
    assert!(d.changes.iter().any(|c| matches!(c, Change::DirectiveRejected { .. })));
    assert!(d.created_tasks.is_empty() && d.state.task("greet").is_none() && d.state.agent("impl").is_none());
    assert!(
        d.context.iter().all(|c| c.source != format!("agent:{LEAD}")),
        "no entry of the directive is recorded"
    );
    assert_eq!(d.state.tasks, before.tasks);
    // The retry carries the error and the block, beside the checkpoint's own items.
    let Action::Supervise { checkpoint } = &d.action else { panic!("{:?}", d.action) };
    let rejected: Vec<&CheckpointItem> =
        checkpoint.items.iter().filter(|i| matches!(i, CheckpointItem::Rejected { .. })).collect();
    let [CheckpointItem::Rejected { error, directive: Some(block) }] = rejected.as_slice() else {
        panic!("{:?}", checkpoint.items)
    };
    assert!(
        error.contains("context entry 1 (kind \"finding\"): status \"superseded\" is not sent"),
        "{error}"
    );
    assert!(error.contains("send the new one with \"supersedes\""), "what to send instead is named: {error}");
    assert_eq!(block, PLAN_WITH_SUPERSEDED_FINDING.trim());
    assert!(checkpoint.items.len() > 1, "the original reason for the turn is still there");
    // The fresh session's prompt shows what was rejected, why, and that none of it applies.
    let prompt = render_supervisor(&d.state, checkpoint, &[], &[], None, &[], &Default::default());
    assert!(prompt.contains("was REJECTED and nothing in it was applied"), "{prompt}");
    assert!(prompt.contains(error.as_str()), "{prompt}");
    assert!(
        prompt.contains("Clippy is clean on the whole workspace") && prompt.contains("\"key\": \"greet\"")
    );
    assert!(prompt.contains("do not repeat the investigation, review or checks"));

    // The corrected directive succeeds, creates its agent and task once, and the rejection is gone.
    let corrected =
        PLAN_WITH_SUPERSEDED_FINDING.replace("\"status\": \"superseded\"", "\"status\": \"claim\"");
    // (With Core's provider choice for the new agent, as Core supplies it.)
    let ok = supervise(&d.state, LEAD, &corrected);
    assert!(!ok.changes.iter().any(|c| matches!(c, Change::DirectiveRejected { .. })));
    assert_eq!(ok.created_tasks, vec!["greet"]);
    assert_eq!(ok.state.agents.iter().filter(|a| a.key == "impl").count(), 1);
    let finding: Vec<_> = ok.context.iter().filter(|c| c.text.contains("Clippy is clean")).collect();
    assert_eq!(finding.len(), 1);
    assert_eq!(finding[0].status, ContextStatus::Claim);
    assert_eq!(ok.state.repairs, 0);
    assert!(
        ok.state.queue.iter().all(|c| c.items.iter().all(|i| !matches!(i, CheckpointItem::Rejected { .. })))
    );
}

#[test]
fn every_invalid_context_entry_is_named_at_once() {
    let err = parse_directive(&org_block(
        r#"{"summary": "x", "context": [
            {"kind": "finding", "text": "a", "status": "superseded"},
            {"kind": "decision", "text": "b", "status": "decided"},
            {"kind": "risk", "text": "c", "status": "verified"},
            {"kind": "observation", "text": "d"}]}"#,
    ))
    .unwrap_err()
    .to_string();
    assert!(err.contains("context entry 1 (kind \"finding\"): status \"superseded\" is not sent"), "{err}");
    assert!(!err.contains("context entry 2"), "a decided decision is valid: {err}");
    assert!(!err.contains("context entry 3"), "a verified risk is lowered to a claim, not refused: {err}");
    assert!(
        err.contains(
            "context entry 4 (kind \"observation\"): observation entries are recorded by Switchyard"
        )
    );
}

/// 2026-12-08 benchmark: every run lost a fresh lead turn (~15k tokens) to a
/// finding or progress entry sent as "decided". Such a status is lowered to
/// "claim" instead: the directive applies, and the context says what changed.
#[test]
fn a_status_a_supervisor_may_not_give_is_recorded_as_a_claim() {
    let plan = PLAN_WITH_SUPERSEDED_FINDING.replace("\"status\": \"superseded\"", "\"status\": \"decided\"");
    let d = supervise(&started(), LEAD, &plan);
    assert!(!d.changes.iter().any(|c| matches!(c, Change::DirectiveRejected { .. })), "{:?}", d.changes);
    assert_eq!(d.created_tasks, vec!["greet"]);
    let finding: Vec<_> = d.context.iter().filter(|c| c.text.contains("Clippy is clean")).collect();
    assert_eq!(finding[0].status, ContextStatus::Claim, "lowered, never raised");
    assert!(d.context.iter().any(|c| c.source == "core"
        && c.text.contains(
            "context entry 1 (kind \"finding\") was sent as \"decided\" and recorded as \"claim\""
        )));
    let verified =
        directive(r#"{"summary": "x", "context": [{"kind": "risk", "text": "c", "status": "verified"}]}"#);
    assert_eq!(verified.context[0].status, Some(ContextStatus::Claim));
    assert_eq!(verified.adjusted.len(), 1);
    let decision =
        directive(r#"{"summary": "x", "context": [{"kind": "decision", "text": "c", "status": "decided"}]}"#);
    assert_eq!(decision.context[0].status, Some(ContextStatus::Decided));
    assert!(decision.adjusted.is_empty());
}

#[test]
fn a_rejection_without_a_block_and_old_saved_state_keep_the_old_wording() {
    // No block at all (the turn ended without one): nothing to show.
    let d = reply(&started(), "I am not sure what to do.");
    let Action::Supervise { checkpoint } = &d.action else { panic!() };
    assert!(checkpoint.items.iter().any(|i| matches!(i, CheckpointItem::Rejected { directive: None, .. })));
    let prompt = render_supervisor(&d.state, checkpoint, &[], &[], None, &[], &Default::default());
    assert!(
        prompt.contains("was rejected and changed nothing: the turn ended without a switchyard-org block")
    );
    // State saved before the block was kept still loads, and writes no empty field.
    let item = CheckpointItem::Rejected { error: "x".into(), directive: None };
    let json = serde_json::to_value(&item).unwrap();
    assert!(!json.to_string().contains("directive"), "{json}");
    let back: CheckpointItem = serde_json::from_value(json).unwrap();
    assert_eq!(back, item);
}

fn unfinished_items(c: &Checkpoint) -> Vec<(Uuid, String, u32)> {
    c.items
        .iter()
        .filter_map(|i| match i {
            CheckpointItem::Unfinished { session, why, earlier } => Some((*session, why.clone(), *earlier)),
            _ => None,
        })
        .collect()
}

fn queued(d: &Decision) -> Checkpoint {
    match &d.action {
        Action::Supervise { checkpoint } => checkpoint.clone(),
        _ => d.state.queue.first().cloned().expect("a queued checkpoint"),
    }
}

/// ADR 0059 addendum: a supervision turn that ends without an accepted directive
/// (interrupted, its session ended, the provider refused it) is asked again with
/// its session named, so Core can show the next fresh session what it did; at
/// most three are kept, older ones counted; an accepted directive consumes them.
#[test]
fn an_unfinished_supervision_turn_reaches_the_next_fresh_session() {
    let mut s = started();
    // Interrupted before Core started a session: there is nothing to show.
    let d = decide(&s, &Input::Interrupted { reason: "Core restarted".into() }).unwrap();
    assert!(unfinished_items(&queued(&d)).is_empty());

    let sessions: Vec<Uuid> = (0..5).map(|_| Uuid::now_v7()).collect();
    s.supervising_session = Some(sessions[0]);
    let d = decide(&s, &Input::Interrupted { reason: "paused by the user".into() }).unwrap();
    assert_eq!(d.state.supervising_session, None);
    let c = queued(&d);
    assert_eq!(c.items[0], CheckpointItem::Plan, "the work is still to do");
    assert_eq!(unfinished_items(&c), vec![(sessions[0], "paused by the user".to_owned(), 0)]);
    // The prompt shows Core's record once, where the item is; without one, says the turn ended.
    let reports = digest::Reports { recovery: Some("RECOVERY-SECTION-1".into()), ..Default::default() };
    let p = render_supervisor(&d.state, &c, &[], &[], None, &[], &reports);
    assert_eq!(p.matches("RECOVERY-SECTION-1").count(), 1, "{p}");
    let p = render_supervisor(&d.state, &c, &[], &[], None, &[], &Default::default());
    assert!(p.contains("ended before Switchyard accepted a directive from it (paused by the user)"), "{p}");

    // Each later unfinished turn adds its session; the newest three are kept, older ones counted.
    let mut state = decide(&d.state, &Input::Resume { now_ms: T0 + 2 }).unwrap().state;
    for (n, sid) in sessions.iter().enumerate().skip(1) {
        assert!(matches!(state.activity, Activity::Supervising { .. }), "{:?}", state.activity);
        assert_eq!(state.supervising_session, None, "a new turn starts without a session");
        state.supervising_session = Some(*sid);
        let d = decide(
            &state,
            &Input::SupervisionFailed {
                agent: LEAD.into(),
                reason: format!("failed {n}"),
                now_ms: T0 + 3,
                setback: None,
            },
        )
        .unwrap();
        state = d.state;
        if state.status != OrgStatus::Running {
            state = decide(&state, &Input::Resume { now_ms: T0 + 4 }).unwrap().state;
        }
    }
    let Activity::Supervising { checkpoint } = &state.activity else { panic!("{:?}", state.activity) };
    let kept = unfinished_items(checkpoint);
    assert_eq!(kept.iter().map(|k| k.0).collect::<Vec<_>>(), sessions[2..].to_vec(), "the newest three");
    assert_eq!(kept[0].2, 2, "the two dropped are counted");
    assert_eq!(checkpoint.items.iter().filter(|i| **i == CheckpointItem::Plan).count(), 1);

    // An accepted directive ends it: nothing unfinished is queued any more.
    state.supervising_session = Some(Uuid::now_v7());
    let d = supervise(
        &state,
        LEAD,
        r#"{"summary": "Plan", "agents": [{"key": "impl", "title": "Implementer", "kind": "specialist",
            "responsibility": "Code", "scope": ["src"], "capabilities": ["coding"]}],
            "tasks": [{"key": "code", "title": "Write it", "work": "implementation", "owner": "impl",
            "acceptance": ["It works"]}]}"#,
    );
    assert_eq!(d.state.supervising_session, None);
    assert!(d.state.queue.iter().all(|c| unfinished_items(c).is_empty()));
    assert!(
        !matches!(&d.action, Action::Supervise { checkpoint } if !unfinished_items(checkpoint).is_empty())
    );
}

#[test]
fn state_saved_before_unfinished_turns_were_kept_still_loads() {
    let s = started();
    let mut json = serde_json::to_value(&s).unwrap();
    assert!(json.get("supervising_session").is_none(), "no empty field is written");
    json.as_object_mut().unwrap().remove("supervising_session");
    let back: OrgState = serde_json::from_value(json).unwrap();
    assert_eq!(back, s);
    let item = CheckpointItem::Unfinished { session: Uuid::now_v7(), why: "x".into(), earlier: 0 };
    let v = serde_json::to_value(&item).unwrap();
    assert!(!v.to_string().contains("earlier"), "{v}");
    assert_eq!(serde_json::from_value::<CheckpointItem>(v).unwrap(), item);
}

/// 2026-12-08: a supervisor names the code a task needs (`refs`); it is kept on
/// the task, replaced by a later correction that names other code, and given to
/// the owner's brief. Bad references are refused with what to send instead.
#[test]
fn a_supervisor_names_the_code_its_specialist_needs() {
    assert_eq!(parse_ref("src/a.rs:10-20"), Some(("src/a.rs", Some((10, 20)))));
    assert_eq!(parse_ref("src/a.rs"), Some(("src/a.rs", None)));
    assert_eq!(parse_ref("dir/b:c.rs"), Some(("dir/b:c.rs", None)), "a colon in a name is a path");
    for bad in ["/etc/passwd", "../x.rs", "src/a.rs:0-5", "src/a.rs:9-3", "src/a.rs:1-999"] {
        assert_eq!(parse_ref(bad), None, "{bad}");
    }
    let plan = |refs: &str| {
        format!(
            r#"{{"summary": "Plan", "agents": [{{"key": "impl", "title": "Implementer", "kind": "specialist",
            "responsibility": "Code", "scope": ["src"], "capabilities": ["coding"]}}],
            "tasks": [{{"key": "code", "title": "Write it", "work": "implementation", "owner": "impl",
            "acceptance": ["It works"], "refs": {refs}}}]}}"#
        )
    };
    let err =
        parse_directive(&format!("```switchyard-org\n{}\n```", plan(r#"["../outside.rs"]"#))).unwrap_err();
    assert!(err.to_string().contains("task code: ref \"../outside.rs\" must be a relative path"), "{err}");

    let d = supervise(&started(), LEAD, &plan(r#"["src/lib.rs:1-40"]"#));
    assert_eq!(d.state.task("code").unwrap().refs, vec!["src/lib.rs:1-40".to_owned()]);
    let brief = worker_brief(&d.state, "code", &[], &[]).unwrap();
    assert_eq!(brief.refs, vec!["src/lib.rs:1-40".to_owned()]);
    let prompt = render_supervisor(
        &d.state,
        &Checkpoint { supervisor: LEAD.into(), task: ROOT.into(), items: vec![CheckpointItem::Plan] },
        &[],
        &[],
        None,
        &[],
        &Default::default(),
    );
    assert!(prompt.contains("\"refs\" (on a task, or on a correct or reassign assessment)"), "{prompt}");
    // A saved team task without refs still loads.
    let mut v = serde_json::to_value(d.state.task("code").unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("refs");
    assert!(serde_json::from_value::<OrgTask>(v).unwrap().refs.is_empty());
}

#[test]
fn the_supervisor_is_told_not_to_rerun_verified_checks() {
    let mut s = started();
    s.tasks.push(OrgTask { key: "code".into(), parent: Some(ROOT.into()), ..objective() });
    let c = Checkpoint {
        supervisor: LEAD.into(),
        task: ROOT.into(),
        items: vec![CheckpointItem::Reported {
            task: "code".into(),
            outcome: WorkerOutcome::Failed { reason: "x".into() },
            evidence: Evidence::default(),
        }],
    };
    let p = render_supervisor(&s, &c, &[], &[], None, &[], &Default::default());
    assert!(p.contains("do not run its builds, lints or tests again to confirm them"), "{p}");
}

/// 2026-12-08: a small task its supervisor marks `auto_accept` is accepted by Core
/// without a supervision turn only when its report is clean; anything else (a
/// failed or unfinished command, no command, a criterion not claimed met, work
/// outside its scope, an incomplete report, another outcome) goes to the
/// supervisor as before.
#[test]
fn a_clean_report_on_an_auto_accept_task_is_accepted_without_a_supervision_turn() {
    let plan = r#"{"summary": "Plan", "agents": [{"key": "impl", "title": "Implementer", "kind": "specialist",
        "responsibility": "Code", "scope": ["src"], "capabilities": ["coding"]}],
        "tasks": [{"key": "code", "title": "Write it", "work": "implementation", "owner": "impl", "scope": ["src"],
        "acceptance": ["It works"], "auto_accept": true}]}"#;
    let s = supervise(&started(), LEAD, plan).state;
    let s = match &s.activity {
        Activity::Working { .. } => s,
        other => panic!("{other:?}"),
    };
    let clean = || TurnChecks { ran: 2, failed: vec![], unfinished: 0, criteria_met: true, changes: 1 };
    let ev = |checks: Option<TurnChecks>, outside: Vec<String>| Evidence {
        changed_files: vec!["src/a.rs".into()],
        outside_scope: outside,
        checks: checks.map(Box::new),
    };
    let d = worked(&s, "code", delivered("Done"), ev(Some(clean()), vec![]));
    assert_eq!(d.state.task("code").unwrap().state, TaskState::Accepted);
    assert!(d.closed_tasks.contains(&("code".to_owned(), true)));
    assert!(
        !d.state.queue.iter().any(|c| c.items.iter().any(|i| matches!(i, CheckpointItem::Reported { .. })))
    );
    assert!(
        d.context.iter().any(|c| c.text.contains("Switchyard accepted Write it without a supervision turn"))
    );

    let cases = [
        ("a failed command", Some(TurnChecks { failed: vec!["cargo test".into()], ..clean() }), vec![]),
        ("an unfinished command", Some(TurnChecks { unfinished: 1, ..clean() }), vec![]),
        ("no command", Some(TurnChecks { ran: 0, ..clean() }), vec![]),
        ("a criterion not claimed met", Some(TurnChecks { criteria_met: false, ..clean() }), vec![]),
        ("no record", None, vec![]),
        ("work outside its scope", Some(clean()), vec!["README.md".to_owned()]),
    ];
    for (why, checks, outside) in cases {
        let d = worked(&s, "code", delivered("Done"), ev(checks, outside));
        assert_eq!(d.state.task("code").unwrap().state, TaskState::Reported, "{why}");
        assert!(
            d.state
                .queue
                .iter()
                .any(|c| c.items.iter().any(|i| matches!(i, CheckpointItem::Reported { .. })))
                || matches!(&d.action, Action::Supervise { .. }),
            "{why}: the supervisor reviews it"
        );
    }
    // An incomplete report, or a task without the flag, is the supervisor's too.
    let t = s.task("code").unwrap().clone();
    assert!(!auto_accepts(&t, &delivered("Done"), &ev(Some(clean()), vec![]), true));
    assert!(!auto_accepts(
        &OrgTask { auto_accept: false, ..t.clone() },
        &delivered("Done"),
        &ev(Some(clean()), vec![]),
        false
    ));
    assert!(!auto_accepts(
        &t,
        &WorkerOutcome::Blocker { summary: "x".into() },
        &ev(Some(clean()), vec![]),
        false
    ));
}

fn entry(seq: i64, kind: ContextKind, task: Option<&str>, text: &str) -> ContextEntry {
    ContextEntry {
        seq,
        kind,
        status: ContextStatus::Claim,
        text: text.into(),
        task: task.map(str::to_owned),
        source: "agent:lead".into(),
        supersedes: None,
    }
}

/// ADR 0063: the lead's prompt starts with the text that is the same on every
/// turn (role, how to answer, providers), and the turn's state follows; the
/// shared context is in its file, with long entries the turn does not decide on
/// as index lines, and the objective and criteria (already in the prompt) left out.
#[test]
fn the_lead_prompt_puts_fixed_text_first_and_indexes_the_shared_context() {
    let d = supervise(&started(), LEAD, PLAN);
    let long = |w: &str| format!("{w} {}", "detail ".repeat(60));
    let mut entries = vec![
        entry(1, ContextKind::Objective, None, &long("OBJECTIVE-TEXT")),
        entry(2, ContextKind::Criterion, None, "CRITERION-TEXT"),
        entry(3, ContextKind::Progress, None, &long("OLD-PROGRESS")),
        entry(4, ContextKind::Finding, Some("greet"), &long("GREET-FINDING")),
    ];
    for i in 0..6 {
        entries.push(entry(10 + i, ContextKind::Decision, None, &long(&format!("DECISION-{i}"))));
    }
    let plan = Checkpoint { supervisor: LEAD.into(), task: ROOT.into(), items: vec![CheckpointItem::Plan] };
    let reported = Checkpoint {
        supervisor: LEAD.into(),
        task: ROOT.into(),
        items: vec![CheckpointItem::Reported {
            task: "greet".into(),
            outcome: WorkerOutcome::Delivered { summary: "done".into() },
            evidence: Evidence::default(),
        }],
    };
    let with_file = digest::Reports { context_file: true, ..Default::default() };
    let render = |c: &Checkpoint, r: &digest::Reports| {
        render_supervisor(&d.state, c, &entries, &["claude_code: m".into()], None, &[], r)
    };
    let (a, b) = (render(&plan, &with_file), render(&reported, &with_file));
    let fixed = |p: &str| p[..p.find("\n# This turn\n").expect("the turn's state")].to_owned();
    assert_eq!(fixed(&a), fixed(&b), "the same fixed text on every turn");
    assert!(fixed(&a).contains("## How to answer") && fixed(&a).contains("claude_code: m"));
    assert!(fixed(&a).contains("Do not poll or sleep inside your turn"));
    assert!(!fixed(&a).contains("## Tasks in your scope"));

    // The context: index lines point to the file; the newest five decisions and
    // the reported task's entries stay in full.
    assert!(b.contains(".switchyard/context.md"));
    assert!(!b.contains("OBJECTIVE-TEXT") && !b.contains("CRITERION-TEXT"), "already in the prompt");
    let full = |p: &str, w: &str| p.lines().any(|l| l.contains(w) && !l.contains("[full text:"));
    let indexed = |p: &str, w: &str| p.lines().any(|l| l.contains(w) && l.contains("[full text:"));
    assert!(indexed(&b, "OLD-PROGRESS"), "{b}");
    assert!(full(&b, "GREET-FINDING"), "the reported task's own entry");
    assert!(indexed(&a, "GREET-FINDING"), "not the plan's concern");
    assert!(indexed(&b, "DECISION-0"), "the oldest decision");
    for i in 1..6 {
        assert!(full(&b, &format!("DECISION-{i}")), "decision {i}");
    }
    // Without the file, every entry is in full.
    let c = render(&reported, &Default::default());
    assert!(!c.contains("[full text:") && full(&c, "OLD-PROGRESS"));

    // The file has every entry in force, newest first.
    let file = context_file(&entries);
    assert!(
        file.contains("OBJECTIVE-TEXT")
            && file.find("DECISION-5").unwrap() < file.find("OLD-PROGRESS").unwrap()
    );

    // A specialist: its task's entries and the newest decisions in full.
    let lines = worker_context_index(&d.state, "greet", &entries);
    assert!(lines.iter().any(|l| l.contains("GREET-FINDING") && !l.contains("[full text:")));
    assert!(lines.iter().any(|l| l.contains("DECISION-0") && l.contains("[full text:")));
    let brief = worker_brief(&d.state, "greet", &entries, &[]).unwrap();
    assert!(brief.shared_context.iter().all(|l| !l.contains("[full text:")), "the brief itself is in full");
    assert_eq!(brief.context_file, None);
}

/// ADR 0063: an implementation turn in which Core recorded no file change and
/// no command only described the work: it goes back to its owner once with
/// "do the work now", without a supervision turn; the second such report, an
/// investigation, a turn that changed a file or ran a command, and a turn
/// without Core's record go to the supervisor as before.
#[test]
fn a_turn_that_only_described_the_work_goes_back_to_its_owner_once() {
    let plan = |work: &str| {
        format!(
            r#"{{"summary": "Plan", "agents": [{{"key": "impl", "title": "Implementer", "kind": "specialist",
            "responsibility": "Code", "scope": ["src"], "capabilities": ["coding"]}}],
            "tasks": [{{"key": "code", "title": "Write it", "work": "{work}", "owner": "impl", "scope": ["src"],
            "acceptance": ["It works"]}}]}}"#
        )
    };
    let s = supervise(&started(), LEAD, &plan("implementation")).state;
    let nothing = TurnChecks { criteria_met: true, ..Default::default() };
    let ev =
        |c: TurnChecks| Evidence { changed_files: vec![], outside_scope: vec![], checks: Some(Box::new(c)) };
    let to_supervisor = |d: &Decision| {
        d.state.queue.iter().any(|c| c.items.iter().any(|i| matches!(i, CheckpointItem::Reported { .. })))
            || matches!(&d.action, Action::Supervise { .. })
    };

    let d = worked(&s, "code", delivered("I will add the function"), ev(nothing.clone()));
    let t = d.state.task("code").unwrap();
    assert!(t.sent_back && t.state != TaskState::Reported, "{:?}", t.state);
    assert!(
        t.current_instructions.iter().chain(&t.instructions).any(|i| i.contains("Do the work now")),
        "{t:?}"
    );
    assert!(!to_supervisor(&d), "no supervision turn");
    assert!(matches!(&d.action, Action::Work { task, .. } if task == "code"), "{:?}", d.action);
    assert!(d.context.iter().any(|c| c.text.contains("sent the task back to it once")));

    assert_eq!(t.turns, 1, "the sent-back turn is not counted by the loop guard");
    // The second time it is the supervisor's.
    let again = worked(&d.state, "code", delivered("Still a plan"), ev(nothing.clone()));
    assert_eq!(again.state.task("code").unwrap().state, TaskState::Reported);
    assert!(to_supervisor(&again));

    for (why, checks) in [
        ("a file change", TurnChecks { changes: 1, ..nothing.clone() }),
        ("a command", TurnChecks { ran: 1, ..nothing.clone() }),
        ("an unfinished command", TurnChecks { unfinished: 1, ..nothing.clone() }),
    ] {
        let d = worked(&s, "code", delivered("Done"), ev(checks));
        assert!(to_supervisor(&d), "{why}");
    }
    let d = worked(&s, "code", delivered("Done"), Evidence::default());
    assert!(to_supervisor(&d), "no record: the supervisor decides");
    let mut corrected = s.clone();
    corrected.task_mut("code").unwrap().corrections = 1;
    let d = worked(&corrected, "code", delivered("Done"), ev(nothing.clone()));
    assert!(to_supervisor(&d), "a turn after a correction is the supervisor's");
    let inv = supervise(&started(), LEAD, &plan("investigation")).state;
    let d = worked(&inv, "code", delivered("Found it"), ev(nothing));
    assert!(to_supervisor(&d), "an investigation changes nothing by design");
}

/// ADR 0063: what earlier teams in the project decided and found, newest team
/// first; only decisions, findings and risks still in force; bounded; and the
/// lead is pointed to it only when there is something in it.
#[test]
fn earlier_teams_knowledge_is_bounded_and_points_the_lead_to_it() {
    assert_eq!(knowledge_file(&[]), None);
    let team = |title: &str, entries: Vec<ContextEntry>| EarlierTeam {
        title: title.into(),
        status: "done".into(),
        entries,
    };
    let old_decision = entry(1, ContextKind::Decision, None, "OLD-DECISION");
    let replaced =
        ContextEntry { seq: 3, supersedes: Some(1), ..entry(3, ContextKind::Decision, None, "NEW-DECISION") };
    let teams = [
        team(
            "Newest",
            vec![
                old_decision,
                entry(2, ContextKind::Progress, None, "PROGRESS"),
                replaced,
                entry(4, ContextKind::Finding, Some("t"), "THE-PARSER-IS-IN-SRC-PARSE"),
            ],
        ),
        team("Older", vec![entry(1, ContextKind::Risk, None, "RISK-OLDER")]),
        team("Nothing to tell", vec![entry(1, ContextKind::Instruction, None, "INSTR")]),
    ];
    let (text, n) = knowledge_file(&teams).unwrap();
    assert_eq!(n, 3, "{text}");
    for want in
        ["NEW-DECISION", "THE-PARSER-IS-IN-SRC-PARSE", "RISK-OLDER", "check an entry against the code"]
    {
        assert!(text.contains(want), "{want}: {text}");
    }
    for not in ["OLD-DECISION", "PROGRESS", "INSTR", "Nothing to tell"] {
        assert!(!text.contains(not), "{not}: {text}");
    }
    assert!(text.find("## Newest").unwrap() < text.find("## Older").unwrap());
    let many: Vec<ContextEntry> =
        (0..200).map(|i| entry(i, ContextKind::Finding, None, &"x".repeat(900))).collect();
    let (big, n) = knowledge_file(&[team("Big", many)]).unwrap();
    assert!(big.len() <= MAX_KNOWLEDGE_BYTES && n < 200, "{} bytes, {n}", big.len());

    let d = supervise(&started(), LEAD, PLAN);
    let c = Checkpoint { supervisor: LEAD.into(), task: ROOT.into(), items: vec![CheckpointItem::Plan] };
    let with = digest::Reports { knowledge: 3, ..Default::default() };
    let p = render_supervisor(&d.state, &c, &[], &[], None, &[], &with);
    assert!(p.contains("left 3 decisions, findings and risks in `.switchyard/knowledge.md`"), "{p}");
    let p = render_supervisor(&d.state, &c, &[], &[], None, &[], &Default::default());
    assert!(!p.contains("knowledge.md"));
}

/// 2026-12-08 benchmark: every run lost a lead turn to the review gate refusing
/// its first "done". When the project requires a review, the lead is told
/// before it plans, in the text that is the same on every turn.
#[test]
fn the_lead_knows_about_a_required_review_before_it_plans() {
    let d = supervise(&started(), LEAD, PLAN);
    let c = Checkpoint { supervisor: LEAD.into(), task: ROOT.into(), items: vec![CheckpointItem::Plan] };
    let required = digest::Reports { review_required: true, ..Default::default() };
    let p = render_supervisor(&d.state, &c, &[], &[], None, &[], &required);
    let fixed = &p[..p.find("\n# This turn\n").unwrap()];
    assert!(
        fixed.contains("## Before delivery")
            && fixed.contains("Plan that review task together with the work")
    );
    let p = render_supervisor(&d.state, &c, &[], &[], None, &[], &Default::default());
    assert!(!p.contains("## Before delivery"));
}
