//! Bounded automatic retry of blocked cards (`auto_retry`), end to end with a
//! loopback model. The retry clock is passed in; no test waits for it.

use chrono::{DateTime, Duration as Span, Utc};
use harness::board::{BlockKind, CardStatus};
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::model_routing::{ModelRoute, ModelTarget};
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Fixture {
    _repo: DisposableRepo,
    api: Api,
    project: String,
    provider: String,
    /// Request bodies, in order.
    requests: Arc<Mutex<Vec<String>>>,
}

fn edit() -> Value {
    json!({"choices":[{"message":{"tool_calls":[{"id":"edit-1","type":"function",
            "function":{"name":"attributed_edit","arguments":json!({
                "path":"app.rs","old_string":"a + b","new_string":"a + b + 1"}).to_string()}}]}}],
        "usage":{"prompt_tokens":1,"completion_tokens":1}})
}

fn answer(text: &str) -> Value {
    json!({"choices":[{"message":{"content":text}}],
        "usage":{"prompt_tokens":1,"completion_tokens":1}})
}

impl Fixture {
    /// `status` is the HTTP status of every model reply.
    fn new(status: u16) -> Self {
        let dir = Controller::scratch("auto-retry");
        std::fs::create_dir_all(&dir).unwrap();
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        let repo = DisposableRepo::new("auto-retry");
        let project = controller.board.create_project("auto retry").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let provider = controller
            .providers
            .create_with_protocol(
                "Retry fixture",
                ProviderKind::Local,
                "test-model",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap()
            .id;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            while let Ok(Some(mut request)) = server.recv_timeout(Duration::from_secs(120)) {
                let mut body = String::new();
                let _ = request.as_reader().read_to_string(&mut body);
                // A request that carries a tool result ends the run.
                let reply = if body.contains("\"role\":\"tool\"") {
                    answer("Updated the fixture.")
                } else {
                    edit()
                };
                seen.lock().unwrap().push(body);
                let _ = request.respond(
                    tiny_http::Response::from_string(reply.to_string()).with_status_code(status),
                );
            }
        });
        let fixture = Self {
            _repo: repo,
            api: Api::new(Arc::new(controller)),
            project,
            provider,
            requests,
        };
        // This check always fails.
        fixture.settings(
            "PATCH",
            json!({"verification_command": "test -f absent"}),
            200,
        );
        fixture
    }

    fn settings(&self, method: &str, body: Value, expected: u16) -> Value {
        let (status, text) = self.api.handle(
            method,
            &format!("/api/projects/{}/settings", self.project),
            &body.to_string(),
        );
        assert_eq!(status, expected, "{method} settings: {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    fn retry_setting(&self, on: bool) {
        self.settings("PATCH", json!({"auto_retry": on}), 200);
    }

    fn controller(&self) -> &Arc<Controller> {
        &self.api.controller
    }

    fn ready_card(&self) -> String {
        let board = &self.controller().board;
        let card = board
            .create_card(&self.project, "Change", "Change the fixture.", 1, &[])
            .unwrap()
            .id;
        board.ready(&card).unwrap();
        self.controller()
            .routes
            .upsert(&ModelRoute {
                key: card.clone(),
                project_id: Some(self.project.clone()),
                primary: ModelTarget {
                    provider_id: self.provider.clone(),
                    model: "test-model".into(),
                },
                fallbacks: vec![],
            })
            .unwrap();
        card
    }

    fn status(&self, card: &str) -> CardStatus {
        self.controller().board.card(card).unwrap().status
    }

    fn events(&self, card: &str, kind: &str) -> Vec<Value> {
        self.controller()
            .board
            .events(card)
            .unwrap()
            .into_iter()
            .filter(|event| event.kind == kind)
            .map(|event| serde_json::from_str(&event.detail).unwrap_or(json!(event.detail)))
            .collect()
    }

    fn outcomes(&self, card: &str) -> Vec<Value> {
        self.events(card, "attempt.run_outcome")
    }

    /// Sweep and wait for the run number `runs` to record its block.
    fn run(&self, card: &str, runs: usize) {
        self.controller().sweep_auto_work().unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            if self.outcomes(card).len() >= runs
                && self.status(card) != CardStatus::Running
                && self
                    .controller()
                    .board
                    .attempts(card)
                    .unwrap()
                    .iter()
                    .all(|attempt| attempt.finished_at.is_some())
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!(
            "card is {:?}: {:#?}",
            self.status(card),
            self.controller().board.events(card).unwrap()
        );
    }

    fn blocked_at(&self, card: &str) -> DateTime<Utc> {
        self.controller()
            .board
            .events(card)
            .unwrap()
            .into_iter()
            .rfind(|event| event.kind == "card.blocked")
            .unwrap()
            .at
    }

    fn retry_at(&self, now: DateTime<Utc>) {
        self.controller()
            .sweep_auto_retry(&self.project, now)
            .unwrap();
    }

    /// A retry step long after every wait of the schedule.
    fn retry_late(&self) {
        self.retry_at(Utc::now() + Span::days(1));
    }

    fn notices(&self, title: &str) -> usize {
        let (status, text) = self.api.handle("GET", "/api/notifications", "");
        assert_eq!(status, 200, "{text}");
        text.matches(&format!("\"title\":\"{title}\"")).count()
    }
}

/// Run a series to the circuit breaker and check the wait schedule.
fn series(f: &Fixture, card: &str, class: &str) {
    f.run(card, 1);
    assert_eq!(f.status(card), CardStatus::Blocked);
    assert_eq!(
        f.outcomes(card)[0]["retry_class"],
        class,
        "{:?}",
        f.outcomes(card)
    );
    for (failures, minutes) in [(1, 2), (2, 10)] {
        let at = f.blocked_at(card);
        f.retry_at(at + Span::minutes(minutes) - Span::seconds(1));
        assert_eq!(f.status(card), CardStatus::Blocked, "before the wait ended");
        f.retry_at(at + Span::minutes(minutes));
        assert_eq!(f.status(card), CardStatus::Ready, "after the wait");
        let retries = f.events(card, "auto_retry.unblocked");
        assert_eq!(retries.len(), failures);
        let event = &retries[failures - 1];
        assert_eq!(event["retry_class"], class);
        assert_eq!(event["retry"], failures);
        assert_eq!(event["limit"], 3);
        assert_eq!(
            event["attempt_id"],
            f.outcomes(card)[failures - 1]["attempt_id"]
        );
        f.run(card, failures + 1);
    }
    let attempts = f.controller().board.attempts(card).unwrap();
    assert_eq!(attempts.len(), 3);
    assert_eq!(f.status(card), CardStatus::Blocked);
    let deadline = Instant::now() + Duration::from_secs(60);
    while f.notices("Circuit breaker") == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(f.notices("Circuit breaker"), 1);
    f.retry_late();
    assert_eq!(f.status(card), CardStatus::Blocked);
    assert_eq!(f.events(card, "auto_retry.unblocked").len(), 2);
    assert_eq!(f.notices("Automatic retry"), 1, "one notice per series");
}

#[test]
fn the_setting_is_off_by_default_and_round_trips() {
    let f = Fixture::new(200);
    assert_eq!(f.settings("GET", Value::Null, 200)["auto_retry"], false);
    assert_eq!(
        f.settings("PATCH", json!({"auto_retry": true}), 200)["auto_retry"],
        true
    );
    // A replacement that omits the switch keeps the saved value.
    assert_eq!(
        f.settings("PUT", json!({"plan_mode": false}), 200)["auto_retry"],
        true
    );
    f.settings("PATCH", json!({"auto_retry": "yes"}), 400);
    f.settings("PATCH", json!({"auto_retry_mark": 0}), 400);
    assert_eq!(
        f.settings("PATCH", json!({"auto_retry": false}), 200)["auto_retry"],
        false
    );
}

#[test]
fn with_the_setting_off_nothing_is_unblocked() {
    let f = Fixture::new(200);
    let card = f.ready_card();
    f.run(&card, 1);
    f.retry_late();
    f.controller().sweep_auto_work().unwrap();
    assert_eq!(f.status(&card), CardStatus::Blocked);
    assert!(f.events(&card, "auto_retry.unblocked").is_empty());
}

#[test]
fn a_failed_check_is_retried_on_the_schedule_until_the_circuit_breaker() {
    let f = Fixture::new(200);
    f.retry_setting(true);
    let card = f.ready_card();
    series(&f, &card, "checks_failed");
    // The second attempt was told why the first one failed.
    let requests = f.requests.lock().unwrap();
    assert!(!requests[0].contains("Previous attempt"));
    assert!(requests[2].contains("Previous attempt 1 failed"));
    assert!(requests[2].contains("Check regression failed"));
}

#[test]
fn the_turn_limit_is_retried_until_the_circuit_breaker() {
    let f = Fixture::new(200);
    f.retry_setting(true);
    f.settings("PATCH", json!({"max_turns": 1}), 200);
    let card = f.ready_card();
    series(&f, &card, "turn_limit");
}

#[test]
fn a_block_from_before_the_setting_was_turned_on_is_left_alone() {
    let f = Fixture::new(200);
    let card = f.ready_card();
    f.run(&card, 1);
    f.retry_setting(true);
    f.retry_late();
    assert_eq!(f.status(&card), CardStatus::Blocked);

    // Off and on again moves the mark past a block that was eligible.
    f.controller().board.unblock_card(&card).unwrap();
    f.run(&card, 2);
    f.retry_setting(false);
    f.retry_late();
    f.retry_setting(true);
    f.retry_late();
    assert_eq!(f.status(&card), CardStatus::Blocked);
    assert!(f.events(&card, "auto_retry.unblocked").is_empty());
}

#[test]
fn turning_the_setting_off_stops_a_running_series() {
    let f = Fixture::new(200);
    f.retry_setting(true);
    let card = f.ready_card();
    f.run(&card, 1);
    f.retry_late();
    f.run(&card, 2);
    f.retry_setting(false);
    f.retry_late();
    assert_eq!(f.status(&card), CardStatus::Blocked);
    assert_eq!(f.events(&card, "auto_retry.unblocked").len(), 1);
}

#[test]
fn a_provider_error_is_never_retried() {
    let f = Fixture::new(500);
    f.retry_setting(true);
    let card = f.ready_card();
    f.run(&card, 1);
    assert_eq!(f.outcomes(&card)[0]["retry_class"], Value::Null);
    f.retry_late();
    assert_eq!(f.status(&card), CardStatus::Blocked);
}

#[test]
fn a_stopped_session_is_never_retried() {
    let f = Fixture::new(200);
    f.retry_setting(true);
    let card = f.ready_card();
    f.run(&card, 1);
    let sessions = f.controller().sessions.card_sessions(&card).unwrap();
    let (status, text) = f
        .api
        .handle("POST", &format!("/api/sessions/{}/stop", sessions[0]), "{}");
    assert_eq!(status, 200, "{text}");
    f.retry_late();
    assert_eq!(f.status(&card), CardStatus::Blocked);
}

#[test]
fn an_operator_block_with_the_same_text_is_never_retried() {
    let f = Fixture::new(200);
    f.retry_setting(true);
    let card = f.ready_card();
    f.run(&card, 1);
    let board = &f.controller().board;
    let reason = board.blocks(&card).unwrap().pop().unwrap().reason;
    board.unblock_card(&card).unwrap();
    board
        .block_card(&card, BlockKind::Transient, &format!("{reason} "))
        .unwrap();
    f.retry_late();
    assert_eq!(f.status(&card), CardStatus::Blocked);
    board.unblock_card(&card).unwrap();
    board
        .block_card(&card, BlockKind::Capability, &reason)
        .unwrap();
    f.retry_late();
    assert_eq!(f.status(&card), CardStatus::Blocked);
    assert!(f.events(&card, "auto_retry.unblocked").is_empty());
}

#[test]
fn two_controllers_and_a_reopen_unblock_one_block_once() {
    let f = Fixture::new(200);
    f.retry_setting(true);
    let card = f.ready_card();
    f.run(&card, 1);
    let dir = f.controller().dir.clone();
    let second = Controller::open_fixture(&dir, 1).unwrap();
    let late = Utc::now() + Span::days(1);
    std::thread::scope(|scope| {
        scope.spawn(|| f.retry_at(late));
        scope.spawn(|| second.sweep_auto_retry(&f.project, late).unwrap());
    });
    f.retry_at(late);
    drop(second);
    let third = Controller::open_fixture(&dir, 1).unwrap();
    third.sweep_auto_retry(&f.project, late).unwrap();
    assert_eq!(f.status(&card), CardStatus::Ready);
    assert_eq!(f.events(&card, "auto_retry.unblocked").len(), 1);
}
