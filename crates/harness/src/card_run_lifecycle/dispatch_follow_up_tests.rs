use super::*;
use crate::agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall};
use crate::agents::{AgentDefinition, AgentScope};
use crate::auto_triage::decision::Decision;
use crate::board::review::automation::Admission;
use crate::fixture::DisposableRepo;
use crate::profiles::ProfileConfig;
use crate::sessions::SessionStatus;
use std::path::Path;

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

// Recovery of work that a stopped controller or a failed worker left behind.

fn reopen(c: Arc<Controller>) -> Arc<Controller> {
    let dir = c.dir.clone();
    assert_eq!(Arc::strong_count(&c), 1, "the old controller must be gone");
    drop(c);
    Arc::new(Controller::open_fixture(&dir, 1).unwrap())
}

fn ready_card(c: &Controller, project: &str, title: &str) -> String {
    let card = c.board.create_card(project, title, "", 1, &[]).unwrap();
    c.board.ready(&card.id).unwrap();
    card.id
}

fn reserve(c: &Controller, project: &str, card: &str) -> String {
    let attempt = format!("attempt-{}", uuid::Uuid::new_v4());
    assert!(c
        .reserve_agent_card(project, card, &attempt, None, false, None)
        .unwrap());
    attempt
}

fn notes(c: &Controller, card: &str, title: &str) -> usize {
    c.notifications
        .list(false)
        .unwrap()
        .iter()
        .filter(|n| n.title == title && n.card_id.as_deref() == Some(card))
        .count()
}

fn assert_outcome_unknown(c: &Controller, card: &str, attempt: &str, reason: &str) {
    assert_eq!(c.board.card(card).unwrap().status, CardStatus::Blocked);
    let attempts = c.board.attempts(card).unwrap();
    assert!(attempts
        .iter()
        .any(|a| a.id == attempt && a.finished_at.is_some()));
    let blocks = c.board.blocks(card).unwrap();
    assert!(
        blocks.iter().any(|b| b.reason.contains(reason)),
        "{blocks:?}"
    );
    let events = c.board.events(card).unwrap();
    for kind in ["attempt.run_outcome", "attempt.released"] {
        assert_eq!(
            events.iter().filter(|e| e.kind == kind).count(),
            1,
            "{kind}"
        );
    }
    let worker = c.lifecycle.run_for_attempt(attempt).unwrap().unwrap();
    assert!(!c.lifecycle.needs_terminal(&worker.id).unwrap());
    assert_eq!(consecutive_failures(&c.board, card).unwrap(), 1);
    assert_eq!(notes(c, card, "Attempt outcome unknown"), 1);
}

#[test]
fn startup_blocks_a_stranded_attempt_and_unblock_starts_a_new_one() {
    let f = Fixture::new();
    let card = ready_card(&f.c, &f.project, "Stranded");
    let other = ready_card(&f.c, &f.project, "Waiting");
    let attempt = reserve(&f.c, &f.project, &card);
    let session =
        f.c.sessions
            .create_card_profile("worker", &f.c.board.card(&card).unwrap())
            .unwrap();
    assert_eq!(f.c.board.active_dispatch_slots(&f.project).unwrap(), 1);

    // A second controller on the same state must not settle live work.
    let second = Controller::open_fixture(&f.c.dir, 1).unwrap();
    assert_eq!(
        second.board.card(&card).unwrap().status,
        CardStatus::Running
    );
    drop(second);

    let c = reopen(f.c);
    if !cfg!(any(target_os = "linux", target_os = "android")) {
        assert_eq!(c.board.card(&card).unwrap().status, CardStatus::Running);
        assert_eq!(notes(&c, &card, "Running card needs a release"), 1);
        return;
    }
    assert_outcome_unknown(
        &c,
        &card,
        &attempt,
        "The controller stopped while this attempt was running.",
    );
    assert_eq!(
        c.sessions.get(&session.id).unwrap().unwrap().status,
        SessionStatus::Unknown
    );
    assert_eq!(c.board.active_dispatch_slots(&f.project).unwrap(), 0);
    let events = c.board.events(&card).unwrap().len();
    let c = reopen(c);
    assert_eq!(c.board.events(&card).unwrap().len(), events);
    assert_eq!(notes(&c, &card, "Attempt outcome unknown"), 1);
    assert_eq!(c.board.attempts(&card).unwrap().len(), 1);

    let next = reserve(&c, &f.project, &other);
    c.board.release_attempt_and_hold(&next).unwrap();
    c.board.unblock_card(&card).unwrap();
    let again = reserve(&c, &f.project, &card);
    assert_ne!(again, attempt);
}

#[test]
fn startup_leaves_parked_stopped_and_unproven_attempts() {
    let f = Fixture::new();
    let parked = ready_card(&f.c, &f.project, "Parked");
    let attempt = reserve(&f.c, &f.project, &parked);
    assert!(f.c.board.release_for_model_phase(&attempt, "{}").unwrap());
    // A resumed phase reuses a session that is older than its attempt.
    let stopped = ready_card(&f.c, &f.project, "Stopped");
    let session =
        f.c.sessions
            .create_card_profile("worker", &f.c.board.card(&stopped).unwrap())
            .unwrap();
    let attempt = reserve(&f.c, &f.project, &stopped);
    f.c.board.record_run_session(&attempt, &session.id).unwrap();
    f.c.sessions.stop(&session.id, None).unwrap();
    let external = {
        let project = f.c.board.create_project("External").unwrap().id;
        let card = ready_card(&f.c, &project, "External");
        assert_eq!(
            f.c.tick_external(&project).unwrap().reserved,
            [card.clone()]
        );
        card
    };
    let unconfined = {
        let project = f.c.board.create_project("Unconfined").unwrap().id;
        let mut settings = ProjectSettings::default();
        settings.sandbox.mode = crate::sandbox::Mode::Off;
        f.c.board.set_project_settings(&project, &settings).unwrap();
        let card = ready_card(&f.c, &project, "Unconfined");
        reserve(&f.c, &project, &card);
        card
    };
    let before = |c: &Controller, card: &str| {
        (
            c.board.card(card).unwrap().status,
            c.board.attempts(card).unwrap(),
        )
    };
    let cards = [parked, stopped, external, unconfined];
    let state: Vec<_> = cards.iter().map(|card| before(&f.c, card)).collect();
    let c = reopen(reopen(f.c));
    for (index, (card, state)) in cards.iter().zip(state).enumerate() {
        if index == 1 && cfg!(any(target_os = "linux", target_os = "android")) {
            assert_eq!(c.board.card(card).unwrap().status, CardStatus::Blocked);
            assert!(c.board.attempts(card).unwrap()[0].finished_at.is_some());
        } else {
            assert_eq!(before(&c, card), state);
        }
    }
    let expected_notes = if cfg!(any(target_os = "linux", target_os = "android")) {
        [0, 0, 1, 1]
    } else {
        [0, 1, 1, 1]
    };
    for (card, expected) in cards.iter().zip(expected_notes) {
        assert_eq!(notes(&c, card, "Running card needs a release"), expected);
    }
    let body = c
        .notifications
        .list(false)
        .unwrap()
        .into_iter()
        .find(|n| {
            n.card_id.as_deref() == Some(cards[3].as_str())
                && n.title == "Running card needs a release"
        })
        .unwrap()
        .body;
    assert!(
        body.contains("could run commands outside the sandbox")
            && body.contains("release the card"),
        "{body}"
    );
}

#[test]
fn a_durable_handoff_is_never_settled_as_unknown() {
    let f = Fixture::new();
    let mut parked = Vec::new();
    for wait in ["model", "operator", "children", "spending"] {
        let card = ready_card(&f.c, &f.project, wait);
        let id = reserve(&f.c, &f.project, &card);
        let board = &f.c.board;
        assert!(match wait {
            "model" => board.release_for_model_phase(&id, "{}"),
            "operator" => board.release_for_interaction(&id, "Answer the question."),
            "children" => board.park_for_children(&id),
            _ => board.release_for_spending_with_checkout(&id, "Spending limit.", None),
        }
        .unwrap());
        let attempt = board.attempts(&card).unwrap().remove(0);
        assert!(attempt.finished_at.is_some(), "{wait}");
        assert_eq!(
            board.card(&card).unwrap().status,
            CardStatus::Blocked,
            "{wait}"
        );
        assert!(!board
            .settle_unknown_attempt(&attempt, None, "unknown", None, &[])
            .unwrap());
        parked.push((card, board.events(&attempt.card_id).unwrap().len()));
    }
    let c = reopen(f.c);
    for (card, events) in parked {
        assert_eq!(c.board.events(&card).unwrap().len(), events);
    }
}

#[test]
fn a_stopped_rework_sends_one_notification_with_one_action() {
    let f = Fixture::new();
    let card = f.triaged("Rework me", 1);
    f.c.auto_sweep_project(&f.project, &f.settings, &Fixture::policy())
        .unwrap();
    let admission =
        f.c.board
            .autonomous_review_admission(&card.id)
            .unwrap()
            .unwrap();
    let session =
        f.c.sessions
            .create_auto_review(
                &admission.reviewer.agent_name,
                &f.project,
                "Review the candidate",
                &admission.reviewer.profile_id,
            )
            .unwrap();
    let claim =
        f.c.board
            .claim_auto_review(&admission, &session)
            .unwrap()
            .unwrap();
    f.c.sessions
        .set_status(&session.id, SessionStatus::Completed)
        .unwrap();
    let session = f.c.sessions.get(&session.id).unwrap().unwrap();
    f.c.board
        .apply_auto_review(
            claim,
            &admission,
            &session,
            r#"{"decision":"request_changes","rationale":"Wrong.","findings":["app.rs:1 is wrong."]}"#,
        )
        .unwrap();
    std::fs::rename(&f.repo.root, f.repo.root.with_extension("moved")).unwrap();
    for _ in 0..2 {
        assert!(f
            .c
            .run_autonomous_review_rework(&admission)
            .unwrap()
            .is_none());
    }
    std::fs::rename(f.repo.root.with_extension("moved"), &f.repo.root).unwrap();
    assert_eq!(
        f.c.board.card(&card.id).unwrap().status,
        CardStatus::Blocked
    );
    assert_eq!(notes(&f.c, &card.id, "Rework did not start"), 1);
    let block = f.c.board.blocks(&card.id).unwrap().pop().unwrap();
    assert!(!block.reason.to_lowercase().contains("manual"), "{block:?}");
    assert!(block
        .reason
        .ends_with("Unblock this card to make the rework eligible again."));
}

fn failed_worker(inject: impl Fn(&Controller) + Send + Sync + 'static) {
    let f = Fixture::new();
    let card = f.triaged("Interrupted", 1);
    let c = f.c.clone();
    let inject = Arc::new(inject);
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(move || {
            inject(&c);
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::Text("Done.".into()),
            ]))])
        })),
        ..Default::default()
    };
    let outcome =
        f.c.auto_sweep_project(&f.project, &f.settings, &policy)
            .unwrap()
            .remove(0);
    assert_eq!(outcome.status, "worker_interrupted", "{outcome:?}");
    assert_eq!(outcome.card_state, CardStatus::Blocked, "{outcome:?}");
    let attempt = f.c.board.attempts(&card.id).unwrap().remove(0);
    assert_outcome_unknown(
        &f.c,
        &card.id,
        &attempt.id,
        "The automatic worker stopped while this attempt was running.",
    );
    assert_eq!(
        notes(&f.c, &card.id, "Automatic dispatch needs attention"),
        0
    );
    assert_eq!(f.c.board.active_dispatch_slots(&f.project).unwrap(), 0);
    let worker = f.c.lifecycle.run_for_card(&card.id).unwrap().unwrap();
    assert_eq!(worker.attempt_id, attempt.id);
}

#[test]
fn a_worker_panic_after_reservation_releases_the_attempt() {
    failed_worker(|_| panic!("injected worker panic"));
}

#[test]
fn a_worker_error_after_reservation_releases_the_attempt() {
    failed_worker(|c| {
        // The run cannot record its own outcome, so it returns an error.
        c.board
            .conn_for_events()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER IF NOT EXISTS injected BEFORE INSERT ON events
                 WHEN NEW.kind='attempt.run_outcome' AND NEW.detail NOT LIKE '%\"outcome\":\"unknown\"%'
                 BEGIN SELECT RAISE(ABORT,'injected outcome failure'); END;",
            )
            .unwrap();
    });
}

#[test]
fn startup_settles_an_orphaned_review_claim_without_a_second_request() {
    let f = Fixture::new();
    let card = f.triaged("Review me", 1);
    f.c.auto_sweep_project(&f.project, &f.settings, &Fixture::policy())
        .unwrap();
    assert_eq!(f.c.board.card(&card.id).unwrap().status, CardStatus::Review);
    let admission =
        f.c.board
            .autonomous_review_admission(&card.id)
            .unwrap()
            .unwrap();
    let session =
        f.c.sessions
            .create_auto_review(
                &admission.reviewer.agent_name,
                &f.project,
                "Review the candidate",
                &admission.reviewer.profile_id,
            )
            .unwrap();
    let claim = f.c.board.claim_auto_review(&admission, &session).unwrap();
    assert!(claim.is_some());
    drop(claim);

    let c = reopen(f.c);
    let finished = |c: &Controller| {
        c.board
            .events(&card.id)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "auto_review.finished")
            .collect::<Vec<_>>()
    };
    let events = finished(&c);
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].detail.contains("needs_operator"), "{events:?}");
    assert!(events[0]
        .detail
        .contains("The controller stopped during the automatic review."));
    assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Review);
    assert_eq!(
        c.sessions.get(&session.id).unwrap().unwrap().status,
        SessionStatus::Unknown
    );
    assert_eq!(notes(&c, &card.id, "Automatic review stopped"), 1);
    // The operator can still ask for a new review of the same candidate.
    let mut manual = admission.clone();
    manual.manual = true;
    manual.implementer_session.clear();
    assert!(matches!(
        c.board
            .manual_review_gate(&manual, Some(&session.id))
            .unwrap(),
        crate::board::review::automation::ManualPreflight::Ready(_)
    ));
    let c = reopen(c);
    c.sweep_auto_review().unwrap();
    assert_eq!(finished(&c).len(), 1);
    assert_eq!(notes(&c, &card.id, "Automatic review stopped"), 1);
    let claims = c
        .board
        .events(&card.id)
        .unwrap()
        .iter()
        .filter(|e| e.kind == "auto_review.claimed")
        .count();
    assert_eq!(claims, 1);
}

#[test]
fn a_released_workers_error_does_not_settle_its_successor() {
    let f = Fixture::new();
    let card = f.triaged("Released", 1);
    let c = f.c.clone();
    let project = f.project.clone();
    let id = card.id.clone();
    let successor = Arc::new(std::sync::OnceLock::new());
    let seen = successor.clone();
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(move || {
            // The operator releases this worker and another takes the card.
            c.release_card(&id).unwrap();
            seen.set(reserve(&c, &project, &id)).unwrap();
            panic!("the released worker fails late");
        })),
        ..Default::default()
    };
    f.c.auto_sweep_project(&f.project, &f.settings, &policy)
        .unwrap();
    assert_eq!(
        f.c.board.card(&card.id).unwrap().status,
        CardStatus::Running
    );
    let next = successor.get().unwrap();
    assert!(f
        .c
        .board
        .attempts(&card.id)
        .unwrap()
        .iter()
        .any(|a| &a.id == next && a.finished_at.is_none()));
}

#[test]
fn startup_trusts_the_recorded_confinement_not_the_current_setting() {
    use crate::sandbox::Mode;
    let f = Fixture::new();
    let mode = |project: &str, mode: Mode| {
        let mut settings = f.c.board.project_settings(project).unwrap();
        settings.sandbox.mode = mode;
        f.c.board.set_project_settings(project, &settings).unwrap();
    };
    let cards: Vec<String> = ["unconfined", "weakened", "older"]
        .into_iter()
        .map(|name| {
            let project = f.c.board.create_project(name).unwrap().id;
            if name == "unconfined" {
                mode(&project, Mode::Off);
            }
            let card = ready_card(&f.c, &project, name);
            let attempt = reserve(&f.c, &project, &card);
            match name {
                "unconfined" => mode(&project, Mode::Required),
                "weakened" => {
                    mode(&project, Mode::Off);
                    mode(&project, Mode::Required);
                }
                _ => {
                    // A row written before the record existed.
                    let _ = f.c.board.conn_for_events().unwrap().execute(
                        "UPDATE card_run_states SET confined=NULL WHERE attempt_id=?1",
                        [&attempt],
                    );
                }
            }
            card
        })
        .collect();
    let c = reopen(f.c);
    for card in cards {
        assert_eq!(c.board.card(&card).unwrap().status, CardStatus::Running);
        assert_eq!(notes(&c, &card, "Running card needs a release"), 1);
    }
}

#[test]
fn a_lost_left_open_notification_is_sent_again() {
    let f = Fixture::new();
    let card = ready_card(&f.c, &f.project, "External");
    assert_eq!(
        f.c.tick_external(&f.project).unwrap().reserved,
        [card.clone()]
    );
    let db = rusqlite::Connection::open(f.c.dir.join("notifications.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER lost BEFORE INSERT ON notifications
         BEGIN SELECT RAISE(ABORT,'injected'); END;",
    )
    .unwrap();
    let c = reopen(f.c);
    assert_eq!(notes(&c, &card, "Running card needs a release"), 0);
    db.execute_batch("DROP TRIGGER lost").unwrap();
    let c = reopen(reopen(c));
    assert_eq!(notes(&c, &card, "Running card needs a release"), 1);
}

/// A triaged card whose reviewer requested changes.
fn rework_pending(f: &Fixture) -> (crate::board::Card, Admission) {
    let card = f.triaged("Rework me", 1);
    f.c.auto_sweep_project(&f.project, &f.settings, &Fixture::policy())
        .unwrap();
    let admission =
        f.c.board
            .autonomous_review_admission(&card.id)
            .unwrap()
            .unwrap();
    let session =
        f.c.sessions
            .create_auto_review(
                &admission.reviewer.agent_name,
                &f.project,
                "Review the candidate",
                &admission.reviewer.profile_id,
            )
            .unwrap();
    let claim =
        f.c.board
            .claim_auto_review(&admission, &session)
            .unwrap()
            .unwrap();
    f.c.sessions
        .set_status(&session.id, SessionStatus::Completed)
        .unwrap();
    let session = f.c.sessions.get(&session.id).unwrap().unwrap();
    f.c.board
        .apply_auto_review(
            claim,
            &admission,
            &session,
            r#"{"decision":"request_changes","rationale":"Wrong.","findings":["app.rs:1 is wrong."]}"#,
        )
        .unwrap();
    (card, admission)
}

#[test]
fn a_panicked_rework_worker_is_settled() {
    let f = Fixture::new();
    let (card, admission) = rework_pending(&f);
    let c = f.c.clone();
    let id = card.id.clone();
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(move || {
            assert_ne!(
                c.board.card(&id).unwrap().status,
                CardStatus::Running,
                "injected rework panic"
            );
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![]))])
        })),
        ..Default::default()
    };
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        f.c.run_autonomous_review_rework_using(&admission, &policy)
    }))
    .expect("the panic must not leave the rework path")
    .unwrap()
    .unwrap();
    assert_eq!(outcome.status, "worker_interrupted");
    let attempts = f.c.board.attempts(&card.id).unwrap();
    assert_eq!(attempts.len(), 2);
    assert!(attempts.iter().all(|a| a.finished_at.is_some()));
    assert_eq!(
        f.c.board.card(&card.id).unwrap().status,
        CardStatus::Blocked
    );
}

#[test]
fn a_rework_worker_error_after_reservation_releases_the_attempt() {
    let f = Fixture::new();
    let (card, admission) = rework_pending(&f);
    let c = f.c.clone();
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(move || {
            // The run cannot record its own outcome, so it returns an error.
            c.board
                .conn_for_events()
                .unwrap()
                .execute_batch(
                    "CREATE TRIGGER IF NOT EXISTS injected BEFORE INSERT ON events
                     WHEN NEW.kind='attempt.run_outcome' AND NEW.detail NOT LIKE '%\"outcome\":\"unknown\"%'
                     BEGIN SELECT RAISE(ABORT,'injected outcome failure'); END;",
                )
                .unwrap();
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![]))])
        })),
        ..Default::default()
    };
    let outcome =
        f.c.run_autonomous_review_rework_using(&admission, &policy)
            .unwrap()
            .unwrap();
    assert_eq!(outcome.status, "worker_interrupted", "{outcome:?}");
    let attempts = f.c.board.attempts(&card.id).unwrap();
    assert_eq!(attempts.len(), 2);
    assert!(attempts.iter().all(|a| a.finished_at.is_some()));
    assert_eq!(
        f.c.board.card(&card.id).unwrap().status,
        CardStatus::Blocked
    );
    assert_eq!(notes(&f.c, &card.id, "Attempt outcome unknown"), 1);
    assert_eq!(f.c.board.active_dispatch_slots(&f.project).unwrap(), 0);
}

#[test]
fn a_panic_in_one_project_does_not_end_the_work_sweep() {
    let f = Fixture::new();
    f.c.board.create_project("Next").unwrap();
    *PANIC_PROJECT.lock().unwrap() = Some(f.project.clone());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f.c.sweep_auto_work()));
    *PANIC_PROJECT.lock().unwrap() = None;
    result.expect("the sweep thread must survive").unwrap();
}

const SERVICE: &str = "/system.slice/entropy.service";
const SESSION: &str = "/user.slice/session-3.scope";

/// A fake `/proc` and cgroup tree for one controller process.
struct FakeHost(std::path::PathBuf);

impl Drop for FakeHost {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl FakeHost {
    fn new() -> Self {
        Self(Controller::scratch("fake-host"))
    }

    fn run<R>(&self, group: &str, open: impl FnOnce() -> R) -> R {
        let proc_root = self.0.join(group.rsplit('/').next().unwrap());
        std::fs::create_dir_all(proc_root.join("self")).unwrap();
        std::fs::write(proc_root.join("self/cgroup"), format!("0::{group}\n")).unwrap();
        for (pid, cwd) in self.processes() {
            std::fs::create_dir_all(proc_root.join(pid.to_string())).unwrap();
            let _ = std::fs::remove_file(proc_root.join(pid.to_string()).join("cwd"));
            #[cfg(unix)]
            std::os::unix::fs::symlink(cwd, proc_root.join(pid.to_string()).join("cwd")).unwrap();
        }
        let dir = self.0.join("cgroup").join(group.trim_start_matches('/'));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cgroup.procs"), "100\n").unwrap();
        let host = crate::card_run_lifecycle::Host {
            proc_root,
            cgroup_root: self.0.join("cgroup"),
            pid: 100,
        };
        crate::card_run_lifecycle::with_test_host(&host, open)
    }

    /// The other processes that the next open sees.
    fn processes(&self) -> Vec<(u32, std::path::PathBuf)> {
        std::fs::read_to_string(self.0.join("processes"))
            .unwrap_or_default()
            .lines()
            .map(|line| (200, line.into()))
            .collect()
    }

    fn work_in(&self, directory: &Path) {
        std::fs::create_dir_all(&self.0).unwrap();
        std::fs::write(self.0.join("processes"), directory.to_str().unwrap()).unwrap();
    }

    fn end_processes(&self) {
        std::fs::remove_file(self.0.join("processes")).unwrap();
        for group in [SERVICE, SESSION] {
            let proc_root = self.0.join(group.rsplit('/').next().unwrap());
            let _ = std::fs::remove_dir_all(proc_root.join("200"));
        }
    }
}

fn sandbox_off(c: &Controller, project: &str) {
    let mut settings = c.board.project_settings(project).unwrap();
    settings.sandbox.mode = crate::sandbox::Mode::Off;
    c.board.set_project_settings(project, &settings).unwrap();
}

/// A fixture whose instances all ran in the service, with one stranded
/// attempt of a run without sandbox.
fn unconfined_stranded(host: &FakeHost) -> (Fixture, String, String) {
    let f = host.run(SERVICE, Fixture::new);
    sandbox_off(&f.c, &f.project);
    let card = ready_card(&f.c, &f.project, "Unconfined");
    let attempt = reserve(&f.c, &f.project, &card);
    // As the run records it when it opens the directory.
    f.c.board
        .record_run_directory(&attempt, &f.repo.root)
        .unwrap();
    (f, card, attempt)
}

fn left_open_body(c: &Controller, card: &str) -> String {
    assert_eq!(c.board.card(card).unwrap().status, CardStatus::Running);
    assert_eq!(notes(c, card, "Running card needs a release"), 1);
    c.notifications
        .list(false)
        .unwrap()
        .into_iter()
        .find(|n| n.card_id.as_deref() == Some(card) && n.title == "Running card needs a release")
        .unwrap()
        .body
}

fn record(c: &Controller) -> String {
    std::fs::read_to_string(c.dir.join("controller-instances")).unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn the_service_proof_settles_an_unconfined_attempt_after_a_restart() {
    let host = FakeHost::new();
    let (f, card, attempt) = unconfined_stranded(&host);
    let c = host.run(SERVICE, || reopen(f.c));
    assert_outcome_unknown(
        &c,
        &card,
        &attempt,
        "The controller stopped while this attempt was running.",
    );
    assert_eq!(c.board.active_dispatch_slots(&f.project).unwrap(), 0);
    assert_eq!(notes(&c, &card, "Running card needs a release"), 0);
    let c = host.run(SERVICE, || reopen(c));
    assert_eq!(c.board.attempts(&card).unwrap().len(), 1);
    assert_eq!(notes(&c, &card, "Attempt outcome unknown"), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn a_new_record_gives_no_proof_and_the_notification_says_why() {
    let host = FakeHost::new();
    let (f, card, _) = unconfined_stranded(&host);
    std::fs::remove_file(f.c.dir.join("controller-instances")).unwrap();
    let c = host.run(SERVICE, || reopen(f.c));
    let body = left_open_body(&c, &card);
    assert!(
        body.contains("An earlier controller instance has no recorded service.")
            && body.contains("release the card"),
        "{body}"
    );
    let c = host.run(SERVICE, || reopen(c));
    left_open_body(&c, &card);
}

#[cfg(target_os = "linux")]
#[test]
fn a_process_in_the_card_directory_blocks_the_proof() {
    for in_worktree in [true, false] {
        let host = FakeHost::new();
        let (f, card, attempt) = unconfined_stranded(&host);
        let worktree = f.c.card_worktree(&card).unwrap()["path"]
            .as_str()
            .map(std::path::PathBuf::from)
            .unwrap();
        // A manual run can also work in the project directory.
        let used = if in_worktree {
            worktree
        } else {
            f.repo.root.clone()
        };
        f.c.board.record_run_directory(&attempt, &used).unwrap();
        host.work_in(&used);
        let c = host.run(SERVICE, || reopen(f.c));
        let body = left_open_body(&c, &card);
        let named = used.canonicalize().unwrap();
        assert!(
            body.contains(&format!(
                "Another process is working in {}",
                named.display()
            )),
            "{body}"
        );
        // A refusal keeps the record, so the next start can still prove it.
        host.end_processes();
        let c = host.run(SERVICE, || reopen(c));
        assert_eq!(c.board.card(&card).unwrap().status, CardStatus::Blocked);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn an_instance_from_another_group_blocks_the_proof_until_the_attempt_is_released() {
    let host = FakeHost::new();
    let (f, card, _) = unconfined_stranded(&host);
    let cli = host.run(SESSION, || Controller::open_quiet(&f.c.dir, 1).unwrap());
    drop(cli);
    let c = host.run(SERVICE, || reopen(f.c));
    let body = left_open_body(&c, &card);
    assert!(
        body.contains("An earlier controller ran in a different service or session"),
        "{body}"
    );
    assert!(record(&c).contains(SESSION));
    let c = host.run(SERVICE, || reopen(c));
    left_open_body(&c, &card);
    assert!(record(&c).contains(SESSION));
    // With no open attempt, the next recovery drops the other instance.
    c.release_card(&card).unwrap();
    let c = host.run(SERVICE, || reopen(c));
    assert!(!record(&c).contains(SESSION));
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn a_confined_attempt_is_settled_without_the_service_proof() {
    let host = FakeHost::new();
    let f = host.run(SESSION, Fixture::new);
    let card = ready_card(&f.c, &f.project, "Confined");
    let attempt = reserve(&f.c, &f.project, &card);
    let c = host.run(SESSION, || reopen(f.c));
    assert_outcome_unknown(
        &c,
        &card,
        &attempt,
        "The controller stopped while this attempt was running.",
    );
}

#[cfg(target_os = "linux")]
#[test]
fn the_service_proof_leaves_stopped_sessions_and_recipes() {
    let host = FakeHost::new();
    let (f, control, _) = unconfined_stranded(&host);
    let mut left = Vec::new();
    for name in ["Stopped", "Recipe"] {
        let project = f.c.board.create_project(name).unwrap().id;
        sandbox_off(&f.c, &project);
        let card = ready_card(&f.c, &project, name);
        let session =
            f.c.sessions
                .create_card_profile("worker", &f.c.board.card(&card).unwrap())
                .unwrap();
        let attempt = reserve(&f.c, &project, &card);
        if name == "Stopped" {
            f.c.board.record_run_session(&attempt, &session.id).unwrap();
            f.c.sessions.stop(&session.id, None).unwrap();
        } else {
            f.c.board
                .conn_for_events()
                .unwrap()
                .execute(
                    "UPDATE cards SET payload=json_set(payload,'$.recipe',json(?2)) WHERE id=?1",
                    [
                        card.as_str(),
                        r#"{"name":"r","version":1,"hash":"h","parameters":{}}"#,
                    ],
                )
                .unwrap();
            assert!(f.c.board.card(&card).unwrap().recipe.is_some());
        }
        left.push((card, attempt));
    }
    let c = host.run(SERVICE, || reopen(f.c));
    assert_eq!(c.board.card(&control).unwrap().status, CardStatus::Blocked);
    for (index, (card, attempt)) in left.into_iter().enumerate() {
        assert_eq!(c.board.card(&card).unwrap().status, CardStatus::Running);
        assert!(c
            .board
            .attempts(&card)
            .unwrap()
            .iter()
            .any(|a| a.id == attempt && a.finished_at.is_none()));
        // An operator-stopped Running card whose death cannot be proven is
        // reported so it is never silently skipped; recipes keep their own path.
        assert_eq!(
            notes(&c, &card, "Running card needs a release"),
            usize::from(index == 0)
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_quiet_open_records_its_instance_and_never_recovers() {
    let host = FakeHost::new();
    let (f, card, _) = unconfined_stranded(&host);
    let dir = f.c.dir.clone();
    drop(f.c);
    let c = host.run(SESSION, || Controller::open_quiet(&dir, 1).unwrap());
    assert_eq!(c.board.card(&card).unwrap().status, CardStatus::Running);
    assert_eq!(notes(&c, &card, "Running card needs a release"), 0);
    assert!(record(&c).contains(SESSION) && record(&c).contains(SERVICE));
}

#[cfg(target_os = "linux")]
#[test]
fn two_handles_on_one_directory_record_one_entry() {
    let host = FakeHost::new();
    let (f, card, _) = unconfined_stranded(&host);
    let second = host.run(SERVICE, || Controller::open_fixture(&f.c.dir, 1).unwrap());
    assert_eq!(
        second.board.card(&card).unwrap().status,
        CardStatus::Running
    );
    assert_eq!(record(&second).matches(SERVICE).count(), 1);
}

/// The enrolled checkout stays behind after a merge. The merged ref holds the
/// prerequisite, so the dependent split card must not wait.
#[test]
fn dependent_split_starts_from_the_merged_base_when_the_checkout_is_behind() {
    use crate::board::auto_triage::ApplyResult;
    use crate::board::review::Reviewer;
    let f = Fixture::new();
    f.repo.git_ok(&["branch", "-M", "main"]);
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
    f.c.auto_sweep_project(&f.project, &f.settings, &Fixture::policy())
        .unwrap();
    let admission =
        f.c.board
            .autonomous_review_admission(&first)
            .unwrap()
            .unwrap();
    f.c.board
        .approve_review(
            &first,
            "Approved and merged on the forge.",
            Some(&admission.attempt_id),
            None,
            Reviewer {
                id: "operator",
                name: "Operator",
            },
        )
        .unwrap();
    f.c.board
        .set_project_location(
            &f.project,
            f.repo.root.to_str().unwrap(),
            Some("git@github.com:example/split.git"),
            Some("main"),
        )
        .unwrap();
    let merged = admission.candidate_revision;
    let project = f.c.board.project(&f.project).unwrap();
    let destination = crate::forge::Destination::from_project(&project).unwrap();
    f.repo.git_ok(&[
        "update-ref",
        &crate::forge::merged_base::reference(&destination),
        &merged,
    ]);
    assert_ne!(f.repo.head(), merged, "the checkout must stay behind");
    let policy = CardRunPolicy {
        router_builder: Some(Box::new(|| {
            InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                ModelResponse::ToolCalls(vec![ToolCall {
                    id: "dependent-edit".into(),
                    name: "attributed_edit".into(),
                    arguments: json!({"path":"app.rs","old_string":"a + b + 1","new_string":"a + b + 2"}),
                }]),
                ModelResponse::Text("Adjusted the merged implementation.".into()),
            ]))])
        })),
        ..Default::default()
    };
    let report =
        f.c.auto_sweep_project_report(&f.project, &f.settings, &policy)
            .unwrap();
    let outcome = report
        .outcomes
        .iter()
        .find(|row| row.card_id == dependent)
        .unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    assert_eq!(outcome.checks["base_revision"], merged);
}

#[cfg(target_os = "linux")]
#[test]
fn a_moved_project_does_not_hide_a_process_where_the_attempt_ran() {
    let host = FakeHost::new();
    let (f, card, attempt) = unconfined_stranded(&host);
    // The attempt ran outside the scratch root, and the project then moved
    // to the fixture repository.
    let ran = std::path::PathBuf::from("/nonexistent-entropy-run-directory");
    f.c.board.record_run_directory(&attempt, &ran).unwrap();
    host.work_in(&ran);
    let c = host.run(SERVICE, || reopen(f.c));
    let body = left_open_body(&c, &card);
    assert!(
        body.contains(&format!("Another process is working in {}", ran.display())),
        "{body}"
    );
}

/// An attempt with no recorded directory has no proof.
#[cfg(target_os = "linux")]
#[test]
fn an_attempt_without_a_recorded_directory_is_not_settled() {
    let host = FakeHost::new();
    let (f, card, attempt) = unconfined_stranded(&host);
    f.c.board
        .conn_for_events()
        .unwrap()
        .execute(
            "UPDATE card_run_states SET run_directory=NULL WHERE attempt_id=?1",
            [&attempt],
        )
        .unwrap();
    let c = host.run(SERVICE, || reopen(f.c));
    let body = left_open_body(&c, &card);
    assert!(body.contains("no record of the directory"), "{body}");
}

/// The retry switch is not a project change for a pending review.
#[test]
fn an_auto_retry_toggle_keeps_a_pending_review_admission_ready() {
    let f = Fixture::new();
    let card = f.triaged("Reviewed", 1);
    f.c.auto_sweep_project(&f.project, &f.settings, &Fixture::policy())
        .unwrap();
    let admission =
        f.c.board
            .autonomous_review_admission(&card.id)
            .unwrap()
            .expect("review admission");
    let ready = || {
        matches!(
            f.c.board.preflight_auto_review(&admission).unwrap(),
            crate::board::review::automation::Preflight::Ready(_)
        )
    };
    assert!(ready());
    for on in [true, false, true] {
        let mut settings = f.c.board.project_settings(&f.project).unwrap();
        settings.auto_retry = on;
        f.c.board
            .set_project_settings(&f.project, &settings)
            .unwrap();
        assert!(ready(), "on: {on}");
    }
}

#[test]
fn a_stopped_card_without_a_report_gets_the_release_path_at_start() {
    let f = Fixture::new();
    let card = ready_card(&f.c, &f.project, "Stranded");
    f.c.tick_external(&f.project).unwrap();
    // As a controller that stopped before the worker ended leaves it.
    f.c.board.cancel(&card).unwrap();
    assert!(f
        .c
        .stalled_cards(&f.project, chrono::Duration::hours(1))
        .unwrap()
        .is_empty());
    let c = reopen(reopen(f.c));
    let listed = c
        .stalled_cards(&f.project, chrono::Duration::hours(1))
        .unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["card_id"], card.as_str());
    assert_eq!(listed[0]["stopped"], true);
    assert_eq!(notes(&c, &card, "Stopped card keeps an open attempt"), 1);
    // Nothing closes without the operator.
    assert!(c.board.attempts(&card).unwrap()[0].finished_at.is_none());
    let released = c.release_card(&card).unwrap();
    assert_eq!(released.status, CardStatus::Canceled);
    assert!(c.board.attempts(&card).unwrap()[0].finished_at.is_some());
}
