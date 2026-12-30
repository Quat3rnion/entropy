use super::*;
use crate::agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall};
use crate::agents::{AgentDefinition, AgentScope};
use crate::auto_triage::decision::Decision;
use crate::fixture::DisposableRepo;
use crate::profiles::ProfileConfig;

#[test]
fn generic_tick_leaves_bound_auto_triage_for_the_scoped_worker() {
    let repo = DisposableRepo::new("generic-auto-triage");
    let c = Controller::open_fixture(&Controller::scratch("generic-auto-triage"), 1).unwrap();
    let project = c.board.create_project("Opted in").unwrap().id;
    crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
    let settings = ProjectSettings {
        auto_triage: true,
        ..Default::default()
    };
    c.board.set_project_settings(&project, &settings).unwrap();
    let auto = c
        .board
        .create_triage_card(&project, "Automatic", "Plan and verify", 9)
        .unwrap();
    let claim = c.board.claim_auto_triage(&auto).unwrap().unwrap();
    let spec = Decision::parse(
        r#"{"kind":"single","specification":{"goal":"Change addition","approach":"Edit app.rs","acceptance_checks":["Verify addition"]}}"#,
    )
    .unwrap();
    c.board.apply_auto_triage(&claim, &spec).unwrap();
    let manual = c
        .board
        .create_card(&project, "Manual", "Explicit operator task", 0, &[])
        .unwrap();
    c.board.ready(&manual.id).unwrap();
    let report = c.tick(&project).unwrap();
    assert_eq!(report.reserved, [manual.id.clone()]);
    assert_eq!(report.waiting[&auto.id], "waiting for autonomous dispatch");
    assert!(c.board.attempts(&manual.id).unwrap()[0]
        .finished_at
        .is_some());
    assert!(c.board.attempts(&auto.id).unwrap().is_empty());
    assert!(!c
        .reserve_card(&project, &auto.id, "attempt-generic-stale-plan")
        .unwrap());
    assert!(c.board.attempts(&auto.id).unwrap().is_empty());
    let (_, explicit) = c
        .tick_for(&project, &auto.id, false, &Default::default())
        .unwrap();
    assert!(explicit.is_some());
}

#[test]
fn automatic_review_rework_seals_full_changes_with_a_new_worker_and_does_not_replay() {
    use crate::board::review::automation::{Admission, Projection};
    use crate::sessions::SessionStatus;
    let repo = DisposableRepo::new("automatic-review-rework");
    let root = Controller::scratch("automatic-review-rework");
    let c = Controller::open_fixture(&root, 1).unwrap();
    let project = c.board.create_project("Rework").unwrap().id;
    crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
    let reviewer = AgentDefinition {
        name: "rework-reviewer".into(),
        scope: AgentScope::Project(project.clone()),
        ..c.agents.global().unwrap()
    };
    c.agents.upsert(&reviewer).unwrap();
    let profile = c
        .save_profile(
            &project,
            None,
            ProfileConfig {
                name: "Reviewer".into(),
                agent: Some(reviewer.name),
                ..Default::default()
            },
        )
        .unwrap();
    let settings = ProjectSettings {
        auto_triage: true,
        auto_review_profile: Some(profile.id.clone()),
        auto_review_binding: Some(c.auto_review_identity(&project, &profile.id).unwrap().2),
        verification_command: Some("test -f app.rs && test -f parser.rs".into()),
        ..Default::default()
    };
    c.board.set_project_settings(&project, &settings).unwrap();
    let card = c
        .board
        .create_triage_card(&project, "Update files", "Update the fixture.", 0)
        .unwrap();
    let triage = c.board.claim_auto_triage(&card).unwrap().unwrap();
    c.board.apply_auto_triage(&triage, &Decision::parse(
        r#"{"kind":"single","specification":{"goal":"Update files","approach":"Edit the fixture","acceptance_checks":["Files exist"]}}"#
    ).unwrap()).unwrap();
    let edit = |old: &str, new: &str, path: &str| {
        ModelResponse::ToolCalls(vec![ToolCall {
            id: "edit".into(),
            name: "attributed_edit".into(),
            arguments: json!({"path":path,"old_string":old,"new_string":new}),
        }])
    };
    let policies = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
        edit("a + b", "a + b + 1", "app.rs"),
        edit("s.len()", "s.trim().len()", "parser.rs"),
        edit("a + b + 1", "a + b + 2", "app.rs"),
    ])));
    let pending = policies.clone();
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(move || {
            let next = pending.lock().unwrap().pop_front().unwrap();
            let mut replies = Vec::new();
            if pending.lock().unwrap().len() == 1 {
                // The rework worker proposes an edit before applying it.
                replies.push(ModelResponse::Text("I would trim the parser input.".into()));
            }
            replies.extend([next, ModelResponse::Text("Updated the fixture.".into())]);
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(replies))])
        })),
        ..Default::default()
    };
    let original = c
        .auto_sweep_project(&project, &settings, &policy)
        .unwrap()
        .remove(0);
    assert_eq!(original.status, "review", "{original:?}");
    let request = |admission: &Admission| {
        let session = c
            .sessions
            .create_auto_review(
                &admission.reviewer.agent_name,
                &project,
                "Review",
                &admission.reviewer.profile_id,
            )
            .unwrap();
        let claim = c
            .board
            .claim_auto_review(admission, &session)
            .unwrap()
            .unwrap();
        c.sessions
            .set_status(&session.id, SessionStatus::Completed)
            .unwrap();
        let session = c.sessions.get(&session.id).unwrap().unwrap();
        c.board.apply_auto_review(claim, admission, &session,
            r#"{"decision":"request_changes","rationale":"More evidence is needed.","findings":["Inspect and update the base fixture."]}"#,
        ).unwrap()
    };
    let first = c
        .board
        .autonomous_review_admission(&card.id)
        .unwrap()
        .unwrap();
    assert_eq!(request(&first), Projection::ReworkPending);
    let mut stale = first.clone();
    stale.reviewer.fingerprint = "changed reviewer".into();
    assert!(c
        .run_autonomous_review_rework_using(&stale, &policy)
        .unwrap()
        .is_none());
    let busy = c
        .board
        .create_card(&project, "Unrelated capacity", "", 0, &[])
        .unwrap();
    c.board.ready(&busy.id).unwrap();
    assert!(c.reserve_card(&project, &busy.id, "unrelated",).unwrap());
    assert!(c
        .run_autonomous_review_rework_using(&first, &policy)
        .unwrap()
        .is_none());
    assert_eq!(c.board.attempts(&card.id).unwrap().len(), 1);
    c.release_card(&busy.id).unwrap();

    let second_outcome = c
        .run_autonomous_review_rework_using(&first, &policy)
        .unwrap()
        .unwrap();
    assert_eq!(second_outcome.status, "review", "{second_outcome:?}");
    let second = c
        .board
        .autonomous_review_admission(&card.id)
        .unwrap()
        .unwrap();
    assert_ne!(first.attempt_id, second.attempt_id);
    assert_ne!(first.implementer_session, second.implementer_session);
    assert_eq!(
        second_outcome.checks["base_revision"],
        original.checks["base_revision"]
    );
    let app = repo.git(&["show", &format!("{}:app.rs", second.candidate_revision)]);
    assert!(
        app.status.success(),
        "{}",
        String::from_utf8_lossy(&app.stderr)
    );
    assert!(
        String::from_utf8_lossy(&app.stdout).contains("a + b + 1"),
        "{app:?}"
    );
    assert!(String::from_utf8(
        repo.git(&["show", &format!("{}:parser.rs", second.candidate_revision)])
            .stdout
    )
    .unwrap()
    .contains("s.trim().len()"));
    assert!(repo.read("parser.rs").contains("s.len()"));
    assert!(c
        .run_autonomous_review_rework_using(&first, &policy)
        .unwrap()
        .is_none());

    assert_eq!(request(&second), Projection::ReworkPending);
    let third_outcome = c
        .run_autonomous_review_rework_using(&second, &policy)
        .unwrap()
        .unwrap();
    assert_eq!(third_outcome.status, "review", "{third_outcome:?}");
    let third = c
        .board
        .autonomous_review_admission(&card.id)
        .unwrap()
        .unwrap();
    assert_eq!(request(&third), Projection::NeedsOperator);
    assert!(c
        .run_autonomous_review_rework_using(&third, &policy)
        .unwrap()
        .is_none());
    assert_eq!(c.board.attempts(&card.id).unwrap().len(), 3);
    assert!(policies.lock().unwrap().is_empty());
}

#[test]
fn automatic_review_rework_cannot_cross_a_human_status_change_after_preview() {
    use crate::board::review::automation::Projection;
    use crate::sessions::SessionStatus;
    let repo = DisposableRepo::new("rework-human-race");
    let c = Controller::open_fixture(&Controller::scratch("rework-human-race"), 1).unwrap();
    let project = c.board.create_project("Rework").unwrap().id;
    crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
    let reviewer = AgentDefinition {
        name: "reviewer".into(),
        scope: AgentScope::Project(project.clone()),
        ..c.agents.global().unwrap()
    };
    c.agents.upsert(&reviewer).unwrap();
    let profile = c
        .save_profile(
            &project,
            None,
            ProfileConfig {
                name: "Reviewer".into(),
                agent: Some(reviewer.name),
                ..Default::default()
            },
        )
        .unwrap();
    let settings = ProjectSettings {
        auto_triage: true,
        auto_review_profile: Some(profile.id.clone()),
        auto_review_binding: Some(c.auto_review_identity(&project, &profile.id).unwrap().2),
        verification_command: Some("test -f app.rs".into()),
        ..Default::default()
    };
    c.board.set_project_settings(&project, &settings).unwrap();
    let card = c
        .board
        .create_triage_card(&project, "Update files", "Update the fixture.", 0)
        .unwrap();
    let claim = c.board.claim_auto_triage(&card).unwrap().unwrap();
    c.board.apply_auto_triage(&claim, &Decision::parse(r#"{"kind":"single","specification":{"goal":"Update files","approach":"Edit the fixture","acceptance_checks":["Files exist"]}}"#).unwrap()).unwrap();
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(|| {
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::ToolCalls(vec![ToolCall {
                    id: "edit".into(),
                    name: "attributed_edit".into(),
                    arguments: json!({"path":"app.rs","old_string":"a + b","new_string":"a + b + 1"}),
                }]),
                ModelResponse::Text("Updated.".into()),
            ]))])
        })),
        ..Default::default()
    };
    assert_eq!(
        c.auto_sweep_project(&project, &settings, &policy).unwrap()[0].status,
        "review"
    );
    let admission = c
        .board
        .autonomous_review_admission(&card.id)
        .unwrap()
        .unwrap();
    let reviewer = c
        .sessions
        .create_auto_review(
            &admission.reviewer.agent_name,
            &project,
            "Review",
            &profile.id,
        )
        .unwrap();
    let claim = c
        .board
        .claim_auto_review(&admission, &reviewer)
        .unwrap()
        .unwrap();
    c.sessions
        .set_status(&reviewer.id, SessionStatus::Completed)
        .unwrap();
    let reviewer = c.sessions.get(&reviewer.id).unwrap().unwrap();
    assert_eq!(c.board.apply_auto_review(claim, &admission, &reviewer,
        r#"{"decision":"request_changes","rationale":"An edge case failed.","findings":["Check the addition."]}"#,
    ).unwrap(), Projection::ReworkPending);
    let preview = c.board.preview_review_rework(&admission).unwrap().unwrap();
    assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Ready);
    c.board.cancel(&card.id).unwrap();
    let pending = Pending {
        implementer: admission.implementer.clone(),
        reviewer: admission.reviewer.clone(),
        work_policy_stamp: admission.work_policy_stamp.clone(),
    };
    assert!(!c
        .reserve_review_rework(
            "stale-rework",
            &admission,
            &preview,
            &reviewer,
            &settings,
            &pending,
            None
        )
        .unwrap());
    assert!(c
        .board
        .autonomous_run_binding("stale-rework")
        .unwrap()
        .is_none());
    assert_eq!(c.board.attempts(&card.id).unwrap().len(), 1);
}

#[test]
fn autonomous_sweep_runs_only_actionable_triage_in_an_enabled_project() {
    let repo = DisposableRepo::new("autonomous-dispatch");
    let c = Controller::open_fixture(&Controller::scratch("autonomous-dispatch"), 1).unwrap();
    let project = c.board.create_project("Enabled").unwrap().id;
    crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
    // This test covers the reviewer-bound path. Auto-dispatch has its own
    // tests, so it stays off here.
    let unbound = ProjectSettings {
        auto_triage: true,
        auto_dispatch: false,
        verification_command: Some("true".into()),
        ..Default::default()
    };
    c.board.set_project_settings(&project, &unbound).unwrap();
    let card = c
        .board
        .create_triage_card(&project, "Fix add", "Describe the addition", 2)
        .unwrap();
    let claim = c.board.claim_auto_triage(&card).unwrap().unwrap();
    let decision = Decision::parse(
        r#"{"kind":"single","specification":{"goal":"Change add","approach":"Edit app.rs","acceptance_checks":["A change is verified"]}}"#,
    )
    .unwrap();
    c.board.apply_auto_triage(&claim, &decision).unwrap();
    let manual_ready = c
        .board
        .create_card(&project, "Manual Ready", "", 3, &[])
        .unwrap();
    c.board.ready(&manual_ready.id).unwrap();
    let manual_todo = c
        .board
        .create_triage_card(&project, "Manual Todo", "", 3)
        .unwrap();
    c.board
        .specify_card(
            &manual_todo.id,
            "Manual work",
            "Review it",
            "Keep it queued",
        )
        .unwrap();
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(|| {
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::ToolCalls(vec![ToolCall {
                    id: "fix".into(),
                    name: "attributed_edit".into(),
                    arguments: json!({
                        "path": "app.rs",
                        "old_string": "a + b",
                        "new_string": "b + a"
                    }),
                }]),
                ModelResponse::Text("Updated addition.".into()),
            ]))])
        })),
        ..Default::default()
    };

    assert!(c
        .auto_sweep_project(&project, &unbound, &policy)
        .unwrap()
        .is_empty());
    assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Todo);

    let reviewer = AgentDefinition {
        name: "reviewer".into(),
        soul_md: String::new(),
        system_prompt: "Review the candidate.".into(),
        model: String::new(),
        planner_model: None,
        editor_model: None,
        tool_allow: Vec::new(),
        scope: AgentScope::Project(project.clone()),
    };
    c.agents.upsert(&reviewer).unwrap();
    let profile = c
        .save_profile(
            &project,
            None,
            ProfileConfig {
                name: "Reviewer".into(),
                agent: Some(reviewer.name.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    let mut settings = ProjectSettings {
        auto_review_profile: Some(profile.id.clone()),
        auto_review_binding: Some(c.auto_review_identity(&project, &profile.id).unwrap().2),
        ..unbound
    };
    c.board
        .set_project_settings(
            &project,
            &ProjectSettings {
                auto_triage: false,
                ..settings.clone()
            },
        )
        .unwrap();
    assert!(c
        .auto_sweep_project(&project, &settings, &policy)
        .unwrap()
        .is_empty());
    assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Todo);
    c.board.set_project_settings(&project, &settings).unwrap();

    // Editing the approved reviewer invalidates its binding, even if
    // project settings are unchanged.
    c.agents.upsert(&reviewer).unwrap();
    assert!(c
        .auto_sweep_project(&project, &settings, &policy)
        .unwrap()
        .is_empty());
    assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Todo);
    settings.auto_review_binding = Some(c.auto_review_identity(&project, &profile.id).unwrap().2);
    c.board.set_project_settings(&project, &settings).unwrap();
    let same_agent = CardRunPolicy {
        agent: Some(reviewer),
        ..Default::default()
    };
    let refusal = c
        .auto_sweep_project(&project, &settings, &same_agent)
        .unwrap();
    assert_eq!(refusal[0].status, "blocked");
    assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Todo);
    assert!(c.board.attempts(&card.id).unwrap().is_empty());

    let outcomes = c.auto_sweep_project(&project, &settings, &policy).unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "review", "{outcomes:?}");
    assert_eq!(outcomes[0].checks["regression"], "passed");
    assert!(outcomes[0].checks["candidate_revision"].is_string());
    let attempts = c.board.attempts(&card.id).unwrap();
    assert_eq!(attempts.len(), 1);
    assert!(attempts[0].finished_at.is_some());
    let admission = c
        .board
        .autonomous_review_admission(&card.id)
        .unwrap()
        .expect("verified candidate must have its original worker binding");
    assert_eq!(admission.attempt_id, attempts[0].id);
    assert_eq!(
        admission.candidate_revision,
        outcomes[0].checks["candidate_revision"]
    );
    assert_eq!(admission.reviewer.profile_id, profile.id);
    assert_eq!(admission.implementer.profile_id, crate::profiles::GENERAL);
    assert_eq!(admission.implementer.agent_name, "worker");
    let sessions = c.sessions.card_sessions(&card.id).unwrap();
    assert_eq!(sessions, [admission.implementer_session.clone()]);
    assert_eq!(
        c.with_current_autonomous_review_worker_using(&admission, &policy, || Ok("current"))
            .unwrap(),
        Some("current"),
    );
    c.sessions
        .set_status(
            &admission.implementer_session,
            crate::sessions::SessionStatus::Waiting,
        )
        .unwrap();
    assert!(c
        .with_current_autonomous_review_worker_using(&admission, &policy, || Ok("current"))
        .unwrap()
        .is_none());
    c.sessions
        .set_status(
            &admission.implementer_session,
            crate::sessions::SessionStatus::Completed,
        )
        .unwrap();
    assert!(c.board.events(&card.id).unwrap().iter().any(|event| {
        event.kind == crate::dispatch::AUTONOMOUS_ATTEMPT_EVENT && event.detail == attempts[0].id
    }));
    assert_eq!(
        c.lifecycle
            .run_for_attempt(&attempts[0].id)
            .unwrap()
            .unwrap()
            .terminal,
        Some(crate::lifecycle::TerminalKind::Completed)
    );
    assert_eq!(
        c.board.card(&manual_ready.id).unwrap().status,
        CardStatus::Ready
    );
    assert!(c.board.attempts(&manual_ready.id).unwrap().is_empty());
    assert_eq!(
        c.board.card(&manual_todo.id).unwrap().status,
        CardStatus::Todo
    );
    assert!(c.board.attempts(&manual_todo.id).unwrap().is_empty());

    let named = AgentDefinition {
        name: "implementer".into(),
        ..c.agents.global().unwrap()
    };
    let named_policy = CardRunPolicy {
        agent: Some(named.clone()),
        ..policy
    };
    let named_card = c
        .board
        .create_triage_card(&project, "Named worker update", "", 2)
        .unwrap();
    let claim = c.board.claim_auto_triage(&named_card).unwrap().unwrap();
    c.board.apply_auto_triage(&claim, &decision).unwrap();
    let outcomes = c
        .auto_sweep_project(&project, &settings, &named_policy)
        .unwrap();
    assert_eq!(outcomes[0].status, "blocked");
    assert!(c.board.attempts(&named_card.id).unwrap().is_empty());
    c.agents.upsert_global(&named).unwrap();
    repo.write("app.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
    let outcomes = c
        .auto_sweep_project(&project, &settings, &named_policy)
        .unwrap();
    assert_eq!(outcomes[0].status, "review", "{outcomes:?}");
    let named_admission = c
        .board
        .autonomous_review_admission(&named_card.id)
        .unwrap()
        .unwrap();
    assert_eq!(named_admission.implementer.agent_name, "implementer");
    assert_eq!(named_admission.implementer.scope, AgentScope::Global);
    assert_ne!(
        named_admission.implementer.fingerprint,
        admission.implementer.fingerprint
    );
    assert_ne!(
        named_admission.implementer_session,
        admission.implementer_session
    );
    assert_eq!(
        c.with_current_autonomous_review_worker_using(&named_admission, &named_policy, || Ok(
            "current"
        ))
        .unwrap(),
        Some("current"),
    );
    c.agents.remove(&named.name, named.scope.clone()).unwrap();
    c.agents.upsert_global(&named).unwrap();
    assert!(c
        .with_current_autonomous_review_worker_using(&named_admission, &named_policy, || Ok(
            "stale"
        ))
        .unwrap()
        .is_none());

    c.board
        .request_changes(&card.id, "operator", "Wait for a manual retry.")
        .unwrap();
    assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Ready);
    assert!(c
        .auto_sweep_project(&project, &settings, &named_policy)
        .unwrap()
        .is_empty());
    assert_eq!(c.board.attempts(&card.id).unwrap().len(), 1);

    repo.write("app.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
    let manual = crate::card_run::run_card(&c, &manual_ready.id, &named_policy).unwrap();
    assert_eq!(manual.status, "review", "{manual:?}");
    let manual_attempt = &c.board.attempts(&manual_ready.id).unwrap()[0].id;
    assert!(c
        .board
        .autonomous_run_binding(manual_attempt)
        .unwrap()
        .is_none());
    assert!(c
        .board
        .autonomous_review_admission(&manual_ready.id)
        .unwrap()
        .is_none());
}
