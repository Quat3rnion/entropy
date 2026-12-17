use super::*;
use crate::agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall};
use crate::agents::{AgentDefinition, AgentScope};
use crate::auto_triage::decision::Decision;
use crate::fixture::DisposableRepo;
use crate::profiles::ProfileConfig;

struct Fixture {
    c: Arc<Controller>,
    repo: DisposableRepo,
    project: String,
    settings: ProjectSettings,
}

impl Fixture {
    fn new() -> Self {
        let repo = DisposableRepo::new("dispatch-follow-up");
        let c = Arc::new(
            Controller::open_fixture(&Controller::scratch("dispatch-follow-up"), 1).unwrap(),
        );
        let project = c.board.create_project("Follow-up").unwrap().id;
        crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
        let agent = AgentDefinition {
            name: "follow-up-reviewer".into(),
            scope: AgentScope::Project(project.clone()),
            ..c.agents.global().unwrap()
        };
        c.agents.upsert(&agent).unwrap();
        let reviewer = c
            .save_profile(
                &project,
                None,
                ProfileConfig {
                    name: "Reviewer".into(),
                    agent: Some(agent.name),
                    ..Default::default()
                },
            )
            .unwrap()
            .id;
        let settings = ProjectSettings {
            auto_triage: true,
            auto_review_profile: Some(reviewer.clone()),
            auto_review_binding: Some(c.auto_review_identity(&project, &reviewer).unwrap().2),
            verification_command: Some("test -f app.rs".into()),
            ..Default::default()
        };
        c.board.set_project_settings(&project, &settings).unwrap();
        Self {
            c,
            repo,
            project,
            settings,
        }
    }

    fn triaged(&self, title: &str, priority: i32) -> crate::board::Card {
        let card = self
            .c
            .board
            .create_triage_card(&self.project, title, "", priority)
            .unwrap();
        let claim = self.c.board.claim_auto_triage(&card).unwrap().unwrap();
        let decision = Decision::parse(r#"{"kind":"single","specification":{"goal":"Update the fixture","approach":"Edit app.rs","acceptance_checks":["app.rs exists"]}}"#).unwrap();
        self.c.board.apply_auto_triage(&claim, &decision).unwrap();
        self.c.board.card(&card.id).unwrap()
    }

    fn policy() -> CardRunPolicy {
        CardRunPolicy {
            router_builder: Some(Box::new(|| {
                InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                    ModelResponse::ToolCalls(vec![ToolCall {
                        id: "fix".into(),
                        name: "attributed_edit".into(),
                        arguments: json!({"path":"app.rs","old_string":"a + b","new_string":"a + b + 1"}),
                    }]),
                    ModelResponse::Text("Updated the fixture.".into()),
                ]))])
            })),
            ..Default::default()
        }
    }
}

fn partial_handoff(finish: bool) {
    let f = Fixture::new();
    let card =
        f.c.board
            .create_triage_card(&f.project, "Implement the counter and its display", "", 1)
            .unwrap();
    let claim = f.c.board.claim_auto_triage(&card).unwrap().unwrap();
    let decision = Decision::parse(r#"{"kind":"single","specification":{"goal":"Implement the counter and display","approach":"Update both files","acceptance_checks":["Increment the counter","Display the counter"]}}"#).unwrap();
    f.c.board.apply_auto_triage(&claim, &decision).unwrap();
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(move || {
            let mut replies = vec![
                ModelResponse::ToolCalls(vec![ToolCall {
                    id: "counter".into(),
                    name: "attributed_edit".into(),
                    arguments: json!({"path":"app.rs","old_string":"a + b","new_string":"a + b + 1"}),
                }]),
                ModelResponse::Text(
                    "Implemented the core. **Not run / follow-up slice**: display.".into(),
                ),
            ];
            if finish {
                replies.push(ModelResponse::ToolCalls(vec![ToolCall {
                    id: "display".into(),
                    name: "attributed_edit".into(),
                    arguments: json!({"path":"display.rs","after":"fn display(n: i32) { println!(\"{n}\"); }\n"}),
                }]));
                replies.push(ModelResponse::Text("IMPLEMENTED 1: app.rs increments the counter.\nIMPLEMENTED 2: display.rs prints the count.".into()));
            } else {
                replies.push(ModelResponse::Text(
                    "IMPLEMENTED 1: app.rs increments the counter.".into(),
                ));
            }
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(replies))])
        })),
        ..Default::default()
    };
    let result =
        f.c.auto_sweep_project(&f.project, &f.settings, &policy)
            .unwrap()
            .remove(0);
    assert_eq!(f.c.board.attempts(&card.id).unwrap().len(), 1);
    if !finish {
        assert_eq!(result.status, "blocked", "{result:?}");
        assert!(result.error.unwrap().contains("every acceptance check"));
        assert!(f
            .c
            .board
            .autonomous_review_admission(&card.id)
            .unwrap()
            .is_none());
        return;
    }
    assert_eq!(result.status, "review", "{result:?}");
    let admission =
        f.c.board
            .autonomous_review_admission(&card.id)
            .unwrap()
            .unwrap();
    assert!(
        crate::verifier::git(
            &f.repo.root,
            &[
                "show",
                &format!("{}:display.rs", admission.candidate_revision)
            ]
        )
        .is_ok(),
        "partial candidate reached review"
    );
}

#[test]
fn partial_handoff_continues_the_same_attempt_before_verification() {
    partial_handoff(true);
}

#[test]
fn partial_handoff_without_progress_stops_before_verification() {
    partial_handoff(false);
}

#[test]
fn dependent_split_waits_for_intact_prerequisite_in_selected_local_base() {
    use crate::board::auto_triage::ApplyResult;
    use crate::board::review::Reviewer;
    let f = Fixture::new();
    let source =
        f.c.board
            .create_triage_card(&f.project, "Split", "", 1)
            .unwrap();
    let claim = f.c.board.claim_auto_triage(&source).unwrap().unwrap();
    let decision = Decision::parse(r#"{"kind":"split","specification":{"goal":"Update","approach":"Two parts","acceptance_checks":["app.rs exists"]},"children":[{"title":"First edit","goal":"Update add","acceptance_checks":["New value"]},{"title":"Uses first","goal":"Adjust value","acceptance_checks":["Adjusted value"],"depends_on":[1]}]}"#).unwrap();
    let ApplyResult::Split { card_ids } = f.c.board.apply_auto_triage(&claim, &decision).unwrap()
    else {
        panic!("split not applied")
    };
    let [first, dependent] = <[String; 2]>::try_from(card_ids).unwrap();
    let first_worker =
        f.c.auto_sweep_project(&f.project, &f.settings, &Fixture::policy())
            .unwrap()
            .remove(0);
    assert_eq!(first_worker.status, "review");
    let first_admission =
        f.c.board
            .autonomous_review_admission(&first)
            .unwrap()
            .unwrap();
    f.c.board
        .approve_review(
            &first,
            "Approved, not yet integrated.",
            Some(&first_admission.attempt_id),
            None,
            Reviewer {
                id: "operator",
                name: "Operator",
            },
        )
        .unwrap();
    assert_eq!(f.c.board.card(&first).unwrap().status, CardStatus::Done);
    let revision = first_admission.candidate_revision;
    f.c.overrides
        .set(
            &crate::overrides::ExecutionOverride {
                card_id: dependent.clone(),
                model: None,
                provider: None,
                skills: Vec::new(),
                tool_allow: None,
                credential_scope: None,
                worktree: false,
                auto_run: false,
                plan_mode: None,
                planner_model: None,
                editor_model: None,
                auto_max_attempts: 3,
                max_turns: None,
                unlimited_run_budget: None,
                base_branch: Some("selected-base".into()),
                revision: 0,
            },
            0,
            &f.c.agents.global().unwrap(),
        )
        .unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = calls.clone();
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(move || {
            observed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::ToolCalls(vec![ToolCall {
                    id: "dependent-edit".into(),
                    name: "attributed_edit".into(),
                    arguments: json!({"path":"app.rs","old_string":"a + b + 1","new_string":"a + b + 2"}),
                }]),
                ModelResponse::Text("Adjusted the integrated implementation.".into()),
            ]))])
        })),
        ..Default::default()
    };
    let sweep = || {
        f.c.auto_sweep_project_report(&f.project, &f.settings, &policy)
            .unwrap()
    };
    let assert_waiting = || {
        let report = sweep();
        assert!(!report.claimed, "{:?}", report.outcomes);
        let outcome = report
            .outcomes
            .iter()
            .find(|row| row.card_id == dependent)
            .unwrap();
        assert_eq!(outcome.status, "waiting_on_integration");
        assert_eq!(
            outcome.checks,
            json!({"regression":"not_run","base":"not_run"})
        );
        assert!(matches!(
            outcome.card_state,
            CardStatus::Todo | CardStatus::Ready
        ));
        assert!(f.c.board.attempts(&dependent).unwrap().is_empty());
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0);
    };
    assert_waiting(); // Selected branch does not exist.
    f.repo.git_ok(&["branch", "selected-base"]);
    assert_waiting(); // Prerequisite is not landed.
    f.repo.git_ok(&["merge", "--ff-only", &revision]);
    assert_waiting(); // Another branch landed it, not the selected one.
    f.repo.git_ok(&["checkout", "selected-base"]);
    f.repo.git_ok(&["merge", "--ff-only", &revision]);
    f.repo.git_ok(&["revert", "--no-edit", &revision]);
    assert_waiting(); // The selected base has ancestry but not the intact patch.
    f.repo.git_ok(&["checkout", &revision, "--", "app.rs"]);
    f.repo
        .write("unrelated.txt", "Not part of the prerequisite.\n");
    f.repo.git_ok(&["add", "--", "app.rs", "unrelated.txt"]);
    f.repo.git_ok(&[
        "commit",
        "-qm",
        "Restore exact tree entry and add unrelated path",
    ]);
    let base = f.repo.head();
    // A local replacement must not alter the immutable base in either the
    // worker tree or the later verifier checkouts.
    f.repo.git_ok(&[
        "replace",
        &base,
        first_worker.checks["base_revision"].as_str().unwrap(),
    ]);
    let report = sweep();
    assert!(report.claimed, "{:?}", report.outcomes);
    let outcome = report
        .outcomes
        .iter()
        .find(|row| row.card_id == dependent)
        .unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    assert_eq!(outcome.checks["base_revision"], base);
    let updated = f.repo.git(&[
        "show",
        &format!(
            "{}:app.rs",
            outcome.checks["candidate_revision"].as_str().unwrap()
        ),
    ]);
    assert!(
        updated.status.success() && String::from_utf8_lossy(&updated.stdout).contains("a + b + 2")
    );
    let retained = f.repo.git(&[
        "show",
        &format!(
            "{}:unrelated.txt",
            outcome.checks["candidate_revision"].as_str().unwrap()
        ),
    ]);
    assert!(
        retained.status.success(),
        "The verified candidate must retain the true base tree."
    );
    assert!(f.repo.read("app.rs").contains("a + b + 1"));
    let events = f.c.board.events(&dependent).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "auto_dispatch.integration_waiting")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "auto_dispatch.integration_ready")
            .count(),
        1
    );
}

#[test]
fn scoped_sweep_does_not_starve_valid_later_cards() {
    let f = Fixture::new();
    let broken = f.triaged("Archived worker", 5);
    let lost =
        f.c.save_profile(
            &f.project,
            None,
            ProfileConfig {
                name: "FormerWorker".into(),
                ..Default::default()
            },
        )
        .unwrap();
    f.c.board.set_owner_profile(&broken.id, &lost.id).unwrap();
    f.c.archive_profile(&f.project, &lost.id).unwrap();
    let good = f.triaged("Working card", 2);
    let later = f.triaged("Next round", 1);
    let report =
        f.c.auto_sweep_project_report(&f.project, &f.settings, &Fixture::policy())
            .unwrap();
    assert!(report.claimed);
    assert!(
        report
            .outcomes
            .iter()
            .any(|outcome| outcome.card_id == good.id && outcome.status == "review"),
        "{:?}",
        report.outcomes
    );
    assert!(f.c.board.attempts(&broken.id).unwrap().is_empty());
    assert!(f.c.board.attempts(&later.id).unwrap().is_empty());
    assert!(f
        .c
        .board
        .events(&broken.id)
        .unwrap()
        .iter()
        .any(|event| event.kind == "auto_dispatch.preflight_failed"));
}

#[test]
fn missing_checkout_is_reported_without_claiming_or_repeating_the_notice() {
    let f = Fixture::new();
    let card = f.triaged("Missing checkout", 1);
    let absent = Controller::scratch("missing-checkout");
    f.c.board
        .set_project_location(&f.project, absent.to_str().unwrap(), None, None)
        .unwrap();
    for _ in 0..2 {
        let report =
            f.c.auto_sweep_project_report(&f.project, &f.settings, &Fixture::policy())
                .unwrap();
        assert!(!report.claimed);
    }
    assert!(f.c.board.attempts(&card.id).unwrap().is_empty());
    let warnings: Vec<_> =
        f.c.board
            .events(&card.id)
            .unwrap()
            .into_iter()
            .filter(|event| event.kind == "auto_dispatch.preflight_failed")
            .collect();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].detail.contains("checkout"));
}

#[test]
fn legacy_auto_run_honors_human_request_changes() {
    let f = Fixture::new();
    let card = f.triaged("Legacy follow-up", 2);
    let (status, body) = crate::server::Api::new(f.c.clone()).handle(
        "PUT",
        &format!("/api/cards/{}/execution", card.id),
        &json!({"auto_run":true}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        f.c.auto_sweep_project(&f.project, &f.settings, &Fixture::policy())
            .unwrap()[0]
            .status,
        "review"
    );
    let predecessor = f.c.board.attempts(&card.id).unwrap().pop().unwrap().id;
    assert!(f.c.auto_sweep().unwrap().is_empty());
    f.c.board
        .request_review_changes(
            &card.id,
            "Change the visible value.",
            Some(&predecessor),
            crate::board::review::Reviewer {
                id: "operator",
                name: "Operator",
            },
            true,
        )
        .unwrap();
    assert_eq!(f.c.board.card(&card.id).unwrap().status, CardStatus::Ready);
    let outcomes = f.c.auto_sweep().unwrap();
    assert!(
        outcomes.iter().any(|outcome| outcome.card_id == card.id),
        "{outcomes:?}"
    );
    let attempts = f.c.board.attempts(&card.id).unwrap();
    assert_eq!(attempts.len(), 2);
    let successor = attempts
        .iter()
        .find(|attempt| attempt.id != predecessor)
        .unwrap();
    assert!(f
        .c
        .board
        .autonomous_run_binding(&successor.id)
        .unwrap()
        .is_none());
}

#[test]
fn assembles_deliberately_delegated_autonomous_parent() {
    use crate::delegation::{AssignmentRecord, AssignmentSpec, Deliverable};
    let f = Fixture::new();
    let parent = f.triaged("Assembly parent", 1);
    let children =
        f.c.board
            .delegate_batch(
                "assemble-test",
                &parent.id,
                vec![AssignmentRecord {
                    parent_id: parent.id.clone(),
                    spec: AssignmentSpec {
                        title: "Report findings".into(),
                        goal: "Read".into(),
                        owner: "worker".into(),
                        deliverable: "A report".into(),
                        files: vec![],
                        tool_allow: None,
                        budget: None,
                    },
                    tools: vec![],
                    ceilings: vec![],
                    budget: Budget::boundless(),
                }],
                false,
            )
            .unwrap();
    let child = &children[0];
    assert!(f.c.resume_delegated_parent(&parent.id).unwrap().is_none());
    f.c.board.ready(child).unwrap();
    assert!(f
        .c
        .reserve_card(&f.project, child, "child-deliverable")
        .unwrap());
    f.c.board
        .finish_delegated_run(
            "child-deliverable",
            "{}",
            None,
            None,
            Some(&Deliverable {
                summary: "Report complete.".into(),
                deltas: vec![],
            }),
        )
        .unwrap();
    let outcome = f.c.resume_delegated_parent(&parent.id).unwrap().unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    assert_eq!(
        f.c.board.card(&parent.id).unwrap().status,
        CardStatus::Review
    );
    let attempt = f.c.board.attempts(&parent.id).unwrap().pop().unwrap();
    assert!(attempt.finished_at.is_some());
    assert!(f
        .c
        .board
        .autonomous_run_binding(&attempt.id)
        .unwrap()
        .is_none());
}

#[test]
fn auto_dispatch_starts_triaged_single_and_child_cards_without_a_reviewer() {
    use crate::board::auto_triage::ApplyResult;
    let f = Fixture::new();
    let settings = ProjectSettings {
        auto_review_profile: None,
        auto_review_binding: None,
        ..f.settings.clone()
    };
    assert!(settings.auto_triage && settings.auto_dispatch);
    f.c.board
        .set_project_settings(&f.project, &settings)
        .unwrap();
    let single = f.triaged("Single", 3);
    let source =
        f.c.board
            .create_triage_card(&f.project, "Split", "", 1)
            .unwrap();
    let claim = f.c.board.claim_auto_triage(&source).unwrap().unwrap();
    let decision = Decision::parse(r#"{"kind":"split","specification":{"goal":"Update","approach":"One part","acceptance_checks":["app.rs exists"]},"children":[{"title":"Child edit","goal":"Update add","acceptance_checks":["New value"]},{"title":"Second edit","goal":"Update parser","acceptance_checks":["Parser value"]}]}"#).unwrap();
    let ApplyResult::Split { card_ids } = f.c.board.apply_auto_triage(&claim, &decision).unwrap()
    else {
        panic!("split not applied")
    };
    let child = card_ids[0].clone();
    // The sweep starts Ready cards only: make both eligible first.
    f.c.board.promote_ready(&f.project).unwrap();
    for id in [&single.id, &child] {
        assert_eq!(f.c.board.card(id).unwrap().status, CardStatus::Ready);
    }
    for _ in 0..2 {
        f.c.auto_sweep_project_report(&f.project, &settings, &CardRunPolicy::default())
            .unwrap();
    }
    for id in [&single.id, &child] {
        assert!(
            !f.c.board.attempts(id).unwrap().is_empty(),
            "the sweep did not start {id}: {:?}",
            f.c.board.events(id).unwrap()
        );
    }
}

#[test]
fn the_sweep_promotes_a_todo_whose_dependencies_are_done_without_a_board_read() {
    let f = Fixture::new();
    let settings = ProjectSettings {
        auto_review_profile: None,
        auto_review_binding: None,
        ..f.settings.clone()
    };
    f.c.board
        .set_project_settings(&f.project, &settings)
        .unwrap();
    let todo =
        f.c.board
            .create_triage_card(&f.project, "Todo", "", 1)
            .unwrap();
    f.c.board
        .specify_card(&todo.id, "Goal", "Approach", "Check")
        .unwrap();
    let parent =
        f.c.board
            .create_card(&f.project, "Parent", "", 0, &[])
            .unwrap();
    let blocked =
        f.c.board
            .create_triage_card(&f.project, "Blocked", "", 1)
            .unwrap();
    f.c.board
        .specify_card(&blocked.id, "Goal", "Approach", "Check")
        .unwrap();
    f.c.board.link(&parent.id, &blocked.id).unwrap();
    assert_eq!(f.c.board.card(&todo.id).unwrap().status, CardStatus::Todo);
    assert_eq!(
        f.c.board.card(&blocked.id).unwrap().status,
        CardStatus::Todo
    );
    // No GET /api/board and no manual tick: only the sweep.
    f.c.auto_sweep_project_report(&f.project, &settings, &CardRunPolicy::default())
        .unwrap();
    assert_ne!(f.c.board.card(&todo.id).unwrap().status, CardStatus::Todo);
    // An open dependency keeps a Todo card waiting.
    assert_eq!(
        f.c.board.card(&blocked.id).unwrap().status,
        CardStatus::Todo
    );
}

#[test]
fn the_sweep_skips_an_offline_project_and_says_so_once() {
    let f = Fixture::new();
    // A local provider exists, but an offline project builds no model adapter.
    f.c.providers
        .create(
            "Local fixture",
            crate::provider_config::ProviderKind::Local,
            "local-model",
            Some("http://127.0.0.1:9"),
            crate::provider_config::AuthSource::None,
        )
        .unwrap();
    let settings = ProjectSettings {
        auto_review_profile: None,
        auto_review_binding: None,
        offline: true,
        ..f.settings.clone()
    };
    f.c.board
        .set_project_settings(&f.project, &settings)
        .unwrap();
    let card =
        f.c.board
            .create_card(&f.project, "Offline", "", 1, &[])
            .unwrap();
    f.c.board.ready(&card.id).unwrap();
    for _ in 0..3 {
        f.c.auto_sweep_project_report(&f.project, &settings, &CardRunPolicy::default())
            .unwrap();
    }
    assert!(f.c.board.attempts(&card.id).unwrap().is_empty());
    assert_eq!(f.c.board.card(&card.id).unwrap().status, CardStatus::Ready);
    let notes: Vec<_> =
        f.c.notifications
            .list(false)
            .unwrap()
            .into_iter()
            .filter(|n| n.body.contains("it is offline"))
            .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].body.contains("not even a local one"));
}

#[test]
fn the_sweep_skips_a_local_only_project_without_a_local_provider_and_says_so() {
    let f = Fixture::new();
    let settings = ProjectSettings {
        auto_review_profile: None,
        auto_review_binding: None,
        local_only: true,
        ..f.settings.clone()
    };
    f.c.board
        .set_project_settings(&f.project, &settings)
        .unwrap();
    let card =
        f.c.board
            .create_card(&f.project, "Local only", "", 1, &[])
            .unwrap();
    f.c.board.ready(&card.id).unwrap();
    f.c.auto_sweep_project_report(&f.project, &settings, &CardRunPolicy::default())
        .unwrap();
    assert!(f.c.board.attempts(&card.id).unwrap().is_empty());
    assert!(f
        .c
        .notifications
        .list(false)
        .unwrap()
        .iter()
        .any(|n| n.body.contains("no enabled local provider")));
}

#[test]
fn one_failing_project_does_not_stop_the_sweep_of_the_next_project() {
    let f = Fixture::new();
    let settings = ProjectSettings {
        auto_review_profile: None,
        auto_review_binding: None,
        ..f.settings.clone()
    };
    f.c.board
        .set_project_settings(&f.project, &settings)
        .unwrap();
    // The sweep of the first project fails.
    let card =
        f.c.board
            .create_card(&f.project, "Fine", "", 1, &[])
            .unwrap();
    f.c.board.ready(&card.id).unwrap();
    let other = f.c.board.create_project("Second").unwrap().id;
    let repo = DisposableRepo::new("dispatch-second");
    crate::git_projects::locate(&f.c.board, &other, repo.root.to_str().unwrap()).unwrap();
    let second = f.c.board.create_card(&other, "Second", "", 1, &[]).unwrap();
    f.c.board.ready(&second.id).unwrap();
    *FAIL_PROJECT.lock().unwrap() = Some(f.project.clone());
    f.c.sweep_auto_work().unwrap();
    assert!(
        !f.c.board.attempts(&second.id).unwrap().is_empty(),
        "an earlier project's error stopped the sweep"
    );
}

#[test]
fn a_panicked_worker_after_reservation_is_persisted_and_not_swallowed() {
    let c = Controller::open_fixture(&Controller::scratch("worker-settle-after"), 1).unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let started = Cell::new(true);
    let payload: Box<dyn std::any::Any + Send> =
        Box::new("fixture panic after dispatch reservation");
    super::settle_worker_end(&c, &started, &send, "card-settle-after", Err(payload));
    drop(send);
    let rows = c.notifications.list(false).unwrap();
    let row = rows
        .iter()
        .find(|n| n.card_id.as_deref() == Some("card-settle-after"))
        .expect("a panicking worker after reservation leaves persisted evidence");
    assert_eq!(row.kind, crate::notifications::NotificationKind::Failed);
    assert!(
        row.body
            .contains("fixture panic after dispatch reservation"),
        "{}",
        row.body
    );
    assert!(
        receive.try_recv().is_err(),
        "no receipt is delivered once the reservation is reported"
    );
}

#[test]
fn a_panicked_worker_before_reservation_reports_a_waiting_refusal() {
    let c = Controller::open_fixture(&Controller::scratch("worker-settle-before"), 1).unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let started = Cell::new(false);
    let payload: Box<dyn std::any::Any + Send> = Box::new("fixture panic before reservation");
    super::settle_worker_end(&c, &started, &send, "card-settle-before", Err(payload));
    drop(send);
    let refusal = receive.recv().expect("the caller still owns the receipt");
    assert!(refusal.is_err());
    assert!(
        refusal
            .unwrap_err()
            .reason
            .contains("ended before reserving"),
        "the refusal must name the wait"
    );
    assert!(
        c.notifications
            .list(false)
            .unwrap()
            .iter()
            .all(|n| n.card_id.as_deref() != Some("card-settle-before")),
        "a pre-reservation panic is a refusal, not a persisted failure"
    );
}
