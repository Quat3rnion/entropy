use super::*;
use crate::agents::{AgentDefinition, AgentScope};
use crate::auto_triage::decision::Decision;
use crate::board::CardStatus;
use crate::card_run::CardRunPolicy;
use crate::fixture::DisposableRepo;
use crate::model_routing::{ModelRoute, ModelTarget};
use crate::profiles::ProfileConfig;
use crate::provider_config::{AuthSource, ProviderKind};
use crate::sandbox::ProjectSettings;
use crate::sessions::SessionStatus;
use serde_json::{json, Value};
use std::time::Duration;
use tiny_http::{Response, Server};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

#[test]
fn reviewer_sweep_signs_off_the_exact_verified_attempt_once() {
    let (c, admission, reviewer, provider, _repo) = verified_card();
    c.gate.set_limit(&provider, Some(1)).unwrap();
    let busy = c.gate.try_acquire(&provider).unwrap();
    c.sweep_auto_review().unwrap();
    assert_eq!(
        c.board.card(&admission.card_id).unwrap().status,
        CardStatus::Review
    );
    assert!(c
        .sessions
        .list(None)
        .unwrap()
        .iter()
        .all(|s| !s.is_auto_review()));
    assert!(reviewer.try_recv().unwrap().is_none());
    drop(busy);

    let request = std::thread::scope(|scope| {
        let model = scope.spawn(|| {
            respond(
                &reviewer,
                json!({"role":"assistant","content":
                    r#"{"decision":"approve","rationale":"The operands were swapped and verification passed.","findings":[]}"#
                }),
            )
        });
        c.sweep_auto_review().unwrap();
        model.join().unwrap()
    });
    assert_eq!(request["model"], "review-fixture");
    assert!(request["tools"].is_null());
    let evidence: Value =
        serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(evidence["candidate_revision"], admission.candidate_revision);
    assert_eq!(evidence["attempt_id"], admission.attempt_id);
    assert!(evidence["patch"]["text"]
        .as_str()
        .unwrap()
        .contains("b + a"));
    assert_eq!(
        c.board.card(&admission.card_id).unwrap().status,
        CardStatus::Done
    );
    let receipt = receipt(&c, &admission);
    let session_id = receipt["reviewer_session"].as_str().unwrap();
    assert_ne!(session_id, admission.implementer_session);
    let session = c.sessions.get(session_id).unwrap().unwrap();
    assert!(session.is_auto_review());
    assert_eq!(session.profile_id, admission.reviewer.profile_id);
    assert_eq!(session.status, SessionStatus::Completed);
    assert!(c.sessions.transcript(session_id).unwrap().is_empty());
    c.sweep_auto_review().unwrap();
    assert!(reviewer.try_recv().unwrap().is_none());
}

#[test]
fn pinned_review_sweep_is_nonblocking_and_duplicate_safe() {
    let (c, admission, reviewer, provider, _repo) = verified_card();
    std::fs::write(
        c.dir.join("worker-connection-recovery.json"),
        json!({(admission.project_id.clone()): provider}).to_string(),
    )
    .unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    let owner = Arc::clone(&c);
    let sweep = std::thread::spawn(move || tx.send(owner.sweep_auto_review()).unwrap());
    let mut request = reviewer
        .recv_timeout(TEST_WAIT)
        .unwrap()
        .expect("the pinned review should reach the provider");
    // The provider does not answer before the test does, so any limit proves it.
    rx.recv_timeout(TEST_WAIT)
        .expect("the sweep must not wait for the pinned provider")
        .unwrap();
    sweep.join().unwrap();
    let mut body = String::new();
    request.as_reader().read_to_string(&mut body).unwrap();
    let review_sessions = || {
        c.sessions
            .list(None)
            .unwrap()
            .iter()
            .filter(|session| session.is_auto_review())
            .count()
    };
    assert_eq!(review_sessions(), 1);
    assert!(c
        .recovering_reviews
        .lock()
        .unwrap()
        .contains(&admission.project_id));

    // The first request is still unanswered. Another sweep must not reserve or
    // send a second review for the same project.
    c.sweep_auto_review().unwrap();
    assert_eq!(review_sessions(), 1);
    assert!(reviewer.try_recv().unwrap().is_none());

    request
        .respond(Response::from_string(
            json!({"choices":[{"message":{"role":"assistant","content":
                r#"{"decision":"approve","rationale":"Verified.","findings":[]}"#}}],
                "usage":{"prompt_tokens":11,"completion_tokens":7}
            })
            .to_string(),
        ))
        .unwrap();
    let deadline = std::time::Instant::now() + TEST_WAIT;
    while c
        .recovering_reviews
        .lock()
        .unwrap()
        .contains(&admission.project_id)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "review did not finish"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        c.board.card(&admission.card_id).unwrap().status,
        CardStatus::Done
    );
}

#[test]
fn reviewer_sweep_preserves_review_and_never_replays_an_uncertain_request() {
    let (c, admission, reviewer, _, _repo) = verified_card();
    std::thread::scope(|scope| {
        let model = scope.spawn(|| {
            let request = reviewer.recv_timeout(TEST_WAIT).unwrap().unwrap();
            // The provider received the request; no usable result is available.
            request.respond(Response::empty(503)).unwrap();
        });
        c.sweep_auto_review().unwrap();
        model.join().unwrap();
    });
    let receipt = receipt(&c, &admission);
    assert_eq!(receipt["result"], "needs_operator");
    assert!(
        receipt["reason"].as_str().unwrap().contains("503"),
        "{receipt}"
    );
    assert!(receipt["verdict"].is_null());
    let id = receipt["reviewer_session"].as_str().unwrap();
    assert_eq!(
        c.sessions.get(id).unwrap().unwrap().status,
        SessionStatus::Unknown
    );
    assert_eq!(
        c.board.card(&admission.card_id).unwrap().status,
        CardStatus::Review
    );
    c.sweep_auto_review().unwrap();
    assert!(reviewer.try_recv().unwrap().is_none());
    assert_eq!(
        c.sessions
            .list(None)
            .unwrap()
            .iter()
            .filter(|s| s.is_auto_review())
            .count(),
        1
    );
}

fn verified_card() -> (Arc<Controller>, Admission, Server, String, DisposableRepo) {
    let repo = DisposableRepo::new("review-sweep");
    let original = repo.read("app.rs");
    let c = Controller::open_fixture(&Controller::scratch("review-sweep"), 1).unwrap();
    let project = c.board.create_project("Review fixture").unwrap().id;
    crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
    let worker = Server::http("127.0.0.1:0").unwrap();
    let reviewer = Server::http("127.0.0.1:0").unwrap();
    route(&c, &project, &worker, "worker", "worker-fixture");
    let provider = route(&c, &project, &reviewer, "independent", "review-fixture");
    let definition = AgentDefinition {
        name: "independent".into(),
        soul_md: String::new(),
        system_prompt: "Check the addition change.".into(),
        model: String::new(),
        planner_model: None,
        editor_model: None,
        tool_allow: vec![],
        scope: AgentScope::Project(project.clone()),
    };
    c.agents.upsert(&definition).unwrap();
    let profile = c
        .save_profile(
            &project,
            None,
            ProfileConfig {
                name: "Independent".into(),
                agent: Some(definition.name),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
    let settings = ProjectSettings {
        auto_triage: true,
        auto_review_profile: Some(profile.clone()),
        auto_review_binding: Some(c.auto_review_identity(&project, &profile).unwrap().2),
        verification_command: Some("true".into()),
        ..Default::default()
    };
    c.board.set_project_settings(&project, &settings).unwrap();
    let card = c
        .board
        .create_triage_card(&project, "Change addition", "Swap the operands", 0)
        .unwrap();
    let claim = c.board.claim_auto_triage(&card).unwrap().unwrap();
    let spec = Decision::parse(
        r#"{"kind":"single","specification":{"goal":"Change addition","approach":"Edit app.rs","acceptance_checks":["Operands are swapped"]}}"#,
    )
    .unwrap();
    c.board.apply_auto_triage(&claim, &spec).unwrap();
    c.board
        .set_completion_contract(&card.id, &["regression"])
        .unwrap();
    std::thread::scope(|scope| {
        let model = scope.spawn(|| {
            assert_eq!(
                respond(&worker, json!({"role":"assistant","content":null,"tool_calls":[{
                    "id":"edit","type":"function","function":{"name":"attributed_edit","arguments":
                    "{\"path\":\"app.rs\",\"old_string\":\"a + b\",\"new_string\":\"b + a\"}"}
                }]}))["model"],
                "worker-fixture"
            );
            respond(&worker, json!({"role":"assistant","content":"Operands swapped."}));
        });
        let outcomes = c
            .auto_sweep_project(&project, &settings, &CardRunPolicy::default())
            .unwrap();
        assert_eq!(outcomes[0].status, "review", "{outcomes:?}");
        model.join().unwrap();
    });
    assert_eq!(
        repo.read("app.rs"),
        original,
        "the enrolled checkout is not the worker workspace"
    );
    let admission = c
        .board
        .autonomous_review_admission(&card.id)
        .unwrap()
        .unwrap();
    (Arc::new(c), admission, reviewer, provider, repo)
}

fn receipt(c: &Controller, admission: &Admission) -> Value {
    let events = c.board.events(&admission.card_id).unwrap();
    let mut matches = events
        .iter()
        .filter(|event| event.kind == "auto_review.finished");
    let event = matches.next().expect("reviewer outcome");
    assert!(matches.next().is_none());
    serde_json::from_str(&event.detail).unwrap()
}

fn route(c: &Controller, project: &str, server: &Server, name: &str, model: &str) -> String {
    let provider = c
        .providers
        .create(
            name,
            ProviderKind::Local,
            model,
            Some(&format!("http://{}/v1", server.server_addr())),
            AuthSource::None,
        )
        .unwrap();
    c.routes
        .upsert(&ModelRoute {
            key: name.into(),
            project_id: Some(project.into()),
            primary: ModelTarget {
                provider_id: provider.id.clone(),
                model: model.into(),
            },
            fallbacks: vec![],
        })
        .unwrap();
    provider.id
}

fn respond(server: &Server, message: Value) -> Value {
    // A loaded host can take longer than a few seconds to send the request.
    // A fixture that gives up first leaves the worker waiting for its own
    // provider timeout.
    let mut request = server
        .recv_timeout(Duration::from_secs(120))
        .unwrap()
        .expect("the configured loopback model should receive a request");
    let mut body = String::new();
    request.as_reader().read_to_string(&mut body).unwrap();
    request
        .respond(Response::from_string(
            json!({"choices":[{"message":message}],"usage":{"prompt_tokens":11,"completion_tokens":7}})
                .to_string(),
        ))
        .unwrap();
    serde_json::from_str(&body).unwrap()
}

#[test]
fn a_paused_reviewer_waits_and_reviews_after_resume() {
    let (c, admission, reviewer, provider, _repo) = verified_card();
    c.gate.set_limit(&provider, Some(0)).unwrap();
    c.sweep_auto_review().unwrap();
    assert!(matches!(
        c.board.preflight_auto_review(&admission).unwrap(),
        Preflight::Ready(_)
    ));

    c.gate.set_limit(&provider, Some(1)).unwrap();
    std::thread::scope(|scope| {
        let model = scope.spawn(|| {
            respond(
                &reviewer,
                json!({"role":"assistant","content":
                    r#"{"decision":"approve","rationale":"Verified.","findings":[]}"#}),
            )
        });
        c.sweep_auto_review().unwrap();
        model.join().unwrap();
    });
    assert_eq!(
        c.board.card(&admission.card_id).unwrap().status,
        CardStatus::Done
    );
}

#[test]
fn an_unsent_review_request_leaves_the_attempt_for_a_later_pass() {
    let (c, admission, reviewer, _, _repo) = verified_card();
    drop(reviewer);
    c.sweep_auto_review().unwrap();
    assert!(matches!(
        c.board.preflight_auto_review(&admission).unwrap(),
        Preflight::Ready(_)
    ));
    // The next pass does not try again at once.
    c.sweep_auto_review().unwrap();
    let sessions = c.sessions.list(None).unwrap();
    assert_eq!(sessions.iter().filter(|s| s.is_auto_review()).count(), 1);
}

#[test]
fn a_review_with_changed_definitions_tells_the_operator() {
    let (c, admission, reviewer, _, _repo) = verified_card();
    let mut definition = c
        .agents
        .list()
        .unwrap()
        .into_iter()
        .find(|definition| definition.name == "independent")
        .unwrap();
    definition.system_prompt = "Changed after the worker run.".into();
    c.agents.upsert(&definition).unwrap();
    c.sweep_auto_review().unwrap();
    c.sweep_auto_review().unwrap();
    assert!(reviewer.try_recv().unwrap().is_none());
    let waits = c
        .notifications
        .list(false)
        .unwrap()
        .into_iter()
        .filter(|n| {
            n.title == "Automatic review waits"
                && n.card_id.as_deref() == Some(admission.card_id.as_str())
        })
        .count();
    assert_eq!(waits, 1);
    assert_eq!(
        c.board.card(&admission.card_id).unwrap().status,
        CardStatus::Review
    );
}

#[test]
fn an_unsent_review_waits_longer_after_each_try() {
    let (c, admission, reviewer, _, _repo) = verified_card();
    drop(reviewer);
    let mut waits = Vec::new();
    for _ in 0..6 {
        c.sweep_auto_review().unwrap();
        let mut delayed = delayed();
        let until = delayed.get_mut(&admission.attempt_id).unwrap();
        waits.push(until.saturating_duration_since(Instant::now()).as_secs());
        // As if the wait passed.
        *until = Instant::now();
    }
    assert!(waits[0] <= 300 && waits[1] > 500, "{waits:?}");
    assert!(waits[4] > 3500 && waits[5] <= 3600, "{waits:?}");
}

#[test]
fn a_card_that_leaves_review_drops_its_retry_state() {
    let (c, admission, reviewer, _, _repo) = verified_card();
    drop(reviewer);
    c.sweep_auto_review().unwrap();
    assert!(delayed().contains_key(&admission.attempt_id));
    // As if a person finished the card.
    c.board
        .conn_for_events()
        .unwrap()
        .execute(
            "UPDATE cards SET status='done', payload=json_set(payload, '$.status', 'done') \
             WHERE id=?1",
            [&admission.card_id],
        )
        .unwrap();
    c.sweep_auto_review().unwrap();
    assert!(!delayed().contains_key(&admission.attempt_id));
}

#[test]
fn a_review_that_ends_during_a_pass_keeps_its_retry_count() {
    let (c, admission, _reviewer, _, _repo) = verified_card();
    let session = c
        .sessions
        .create_auto_review(
            &admission.reviewer.agent_name,
            &admission.project_id,
            SESSION_GOAL,
            &admission.reviewer.profile_id,
        )
        .unwrap();
    assert!(c
        .board
        .claim_auto_review(&admission, &session)
        .unwrap()
        .is_some());
    unsent_delay(&c.dir, &admission.card_id, &admission.attempt_id);
    delayed().insert(
        admission.attempt_id.clone(),
        Instant::now() + Duration::from_secs(3600),
    );

    // The background review holds the project. The pass stops where it reads
    // that, and the review ends as unsent at this moment.
    let mut running = c.recovering_reviews.lock().unwrap();
    running.insert(admission.project_id.clone());
    let owner = Arc::clone(&c);
    let sweep = std::thread::spawn(move || owner.sweep_auto_review());
    std::thread::sleep(Duration::from_secs(3));
    assert!(c
        .board
        .release_unsent_review(&admission.card_id, &admission.attempt_id, &session.id)
        .unwrap());
    running.remove(&admission.project_id);
    drop(running);
    sweep.join().unwrap().unwrap();

    assert!(
        tries().contains_key(&admission.attempt_id),
        "the count of an open attempt was dropped"
    );
    assert!(delayed().contains_key(&admission.attempt_id));
}
