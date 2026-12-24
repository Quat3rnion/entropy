//! Auto-dispatch: the background sweep starts Ready cards by default.

use harness::board::CardStatus;
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::model_routing::{ModelRoute, ModelTarget};
use harness::overrides::ExecutionOverride;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

struct Gate(Mutex<bool>, Condvar);

impl Gate {
    fn open() -> Arc<Self> {
        Arc::new(Self(Mutex::new(true), Condvar::new()))
    }

    fn closed() -> Arc<Self> {
        Arc::new(Self(Mutex::new(false), Condvar::new()))
    }

    fn release(&self) {
        *self.0.lock().unwrap() = true;
        self.1.notify_all();
    }

    fn wait(&self) {
        let mut open = self.0.lock().unwrap();
        while !*open {
            open = self.1.wait(open).unwrap();
        }
    }
}

struct Fixture {
    _repo: DisposableRepo,
    api: Api,
    project: String,
    provider: String,
}

impl Fixture {
    fn new(capacity: usize) -> Self {
        let dir = Controller::scratch("auto-dispatch");
        std::fs::create_dir_all(&dir).unwrap();
        let controller = Controller::open_fixture(&dir, capacity).unwrap();
        let repo = DisposableRepo::new("auto-dispatch");
        let project = controller.board.create_project("auto dispatch").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        let api = Api::new(Arc::new(controller));
        let fixture = Self {
            _repo: repo,
            api,
            project,
            provider: String::new(),
        };
        // Verify with a fast command: the fixture repository has no tests.
        fixture.settings(
            "PATCH",
            json!({"verification_command": "test -f app.rs"}),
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

    /// A provider that edits `app.rs` on the first request of a card (when
    /// `edits` is set) and answers on the next. Every other request waits for
    /// `gate` once.
    fn provider(&mut self, gate: Arc<Gate>, edits: bool) -> Arc<AtomicUsize> {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let provider = self
            .api
            .controller
            .providers
            .create_with_protocol(
                "Dispatch fixture",
                ProviderKind::Local,
                "test-model",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap();
        self.provider = provider.id;
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        std::thread::spawn(move || {
            while let Ok(Some(mut request)) = server.recv_timeout(Duration::from_secs(60)) {
                let mut body = String::new();
                let _ = request.as_reader().read_to_string(&mut body);
                let first = seen.fetch_add(1, Ordering::SeqCst) % 2 == 0;
                if first {
                    gate.wait();
                }
                // A request that already carries a tool result is the second.
                let reply = if edits && !body.contains("\"role\":\"tool\"") {
                    edit()
                } else {
                    answer("Updated the fixture.")
                };
                let _ = request.respond(tiny_http::Response::from_string(reply.to_string()));
            }
        });
        count
    }

    /// A provider whose reply to request `n` comes from `reply(n, body)`.
    fn scripted_provider(
        &mut self,
        gate: Arc<Gate>,
        reply: impl Fn(usize, &str) -> Value + Send + 'static,
    ) -> Arc<AtomicUsize> {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let provider = self
            .api
            .controller
            .providers
            .create_with_protocol(
                "Scripted fixture",
                ProviderKind::Local,
                "test-model",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap();
        self.provider = provider.id;
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        std::thread::spawn(move || {
            while let Ok(Some(mut request)) = server.recv_timeout(Duration::from_secs(60)) {
                let mut body = String::new();
                let _ = request.as_reader().read_to_string(&mut body);
                let n = seen.fetch_add(1, Ordering::SeqCst);
                gate.wait();
                let _ = request.respond(tiny_http::Response::from_string(
                    reply(n, &body).to_string(),
                ));
            }
        });
        count
    }

    /// Request 0 returns the plan. After that the card edits and answers.
    fn provider_for_plan(&mut self) -> Arc<AtomicUsize> {
        self.scripted_provider(Gate::open(), |n, body| {
            if n == 0 {
                plan_json()
            } else if body.contains("\"role\":\"tool\"") {
                answer("Updated the fixture.")
            } else {
                edit()
            }
        })
    }

    fn call(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let (status, text) = self.api.handle(method, path, &body.to_string());
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    fn route(&self, card: &str) {
        self.api
            .controller
            .routes
            .upsert(&ModelRoute {
                key: card.into(),
                project_id: Some(self.project.clone()),
                primary: ModelTarget {
                    provider_id: self.provider.clone(),
                    model: "test-model".into(),
                },
                fallbacks: vec![],
            })
            .unwrap();
    }

    fn ready_card(&self, title: &str, priority: i32) -> String {
        let board = &self.api.controller.board;
        let card = board
            .create_card(&self.project, title, "Change the fixture.", priority, &[])
            .unwrap()
            .id;
        board.ready(&card).unwrap();
        self.route(&card);
        card
    }

    fn status(&self, card: &str) -> CardStatus {
        self.api.controller.board.card(card).unwrap().status
    }

    fn sweep(&self) {
        self.api.controller.sweep_auto_work().unwrap();
    }

    fn wait_for(&self, card: &str, status: CardStatus) {
        self.wait_until(card, |current| current == status);
    }

    fn wait_until(&self, card: &str, done: impl Fn(CardStatus) -> bool) {
        let status = "the wanted state";
        let deadline = Instant::now() + TEST_WAIT;
        while Instant::now() < deadline {
            if done(self.status(card)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let events: Vec<_> = self
            .api
            .controller
            .board
            .events(card)
            .unwrap()
            .into_iter()
            .map(|event| format!("{} {}", event.kind, event.detail))
            .collect();
        panic!(
            "card {card} is {:?}, not {status}: {events:#?}",
            self.status(card)
        );
    }

    /// Give a wrongly started run time to show itself.
    fn settle(&self) {
        std::thread::sleep(Duration::from_millis(1500));
    }
}

fn edit() -> Value {
    json!({
        "choices":[{"message":{"tool_calls":[{"id":"edit-1","type":"function",
            "function":{"name":"attributed_edit","arguments":json!({
                "path":"app.rs","old_string":"a + b","new_string":"a + b + 1"}).to_string()}}]}}],
        "usage":{"prompt_tokens":1,"completion_tokens":1}
    })
}

/// An attributed_edit whose `old_string` does not exist: the workspace layer
/// rejects it with a recoverable tool error the worker can correct next turn.
fn edit_with(id: &str, old_string: &str, new_string: &str) -> Value {
    json!({
        "choices":[{"message":{"tool_calls":[{"id":id,"type":"function",
            "function":{"name":"attributed_edit","arguments":json!({
                "path":"app.rs","old_string":old_string,"new_string":new_string}).to_string()}}]}}],
        "usage":{"prompt_tokens":1,"completion_tokens":1}
    })
}

fn answer(text: &str) -> Value {
    json!({"choices":[{"message":{"content":text}}],
        "usage":{"prompt_tokens":1,"completion_tokens":1}})
}

#[test]
fn auto_dispatch_is_on_by_default_and_the_setting_is_validated() {
    let f = Fixture::new(1);
    assert_eq!(f.settings("GET", Value::Null, 200)["auto_dispatch"], true);
    assert_eq!(
        f.settings("PATCH", json!({"auto_dispatch": false}), 200)["auto_dispatch"],
        false
    );
    f.settings("PATCH", json!({"auto_dispatch": "yes"}), 400);
    // A replacement that omits the switch keeps the saved value.
    f.settings("PUT", json!({"plan_mode": false}), 200);
    assert_eq!(f.settings("GET", Value::Null, 200)["auto_dispatch"], false);
    assert_eq!(
        f.settings("PATCH", json!({"auto_dispatch": true}), 200)["auto_dispatch"],
        true
    );
}

#[test]
fn a_manual_ready_card_starts_on_the_sweep_and_ends_in_review_without_a_reviewer() {
    let mut f = Fixture::new(1);
    let calls = f.provider(Gate::open(), true);
    let card = f.ready_card("Manual change", 1);
    f.sweep();
    f.wait_for(&card, CardStatus::Review);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(f.api.controller.board.attempts(&card).unwrap().len() == 1);
}

#[test]
fn nothing_starts_when_auto_dispatch_is_off() {
    let mut f = Fixture::new(1);
    let calls = f.provider(Gate::open(), true);
    f.settings("PATCH", json!({"auto_dispatch": false}), 200);
    let card = f.ready_card("Manual change", 1);
    f.sweep();
    f.settle();
    assert_eq!(f.status(&card), CardStatus::Ready);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(f.api.controller.board.attempts(&card).unwrap().is_empty());
    // Turning it on starts the same card.
    f.settings("PATCH", json!({"auto_dispatch": true}), 200);
    f.sweep();
    f.wait_for(&card, CardStatus::Review);
}

#[test]
fn the_retry_limit_stops_a_card_that_keeps_failing() {
    let mut f = Fixture::new(1);
    let calls = f.provider(Gate::open(), true);
    // A run that fails: the model endpoint is gone.
    let card = f.ready_card("Failing change", 1);
    let broken = f
        .api
        .controller
        .providers
        .create_with_protocol(
            "Broken",
            ProviderKind::Local,
            "test-model",
            Some("http://127.0.0.1:9"),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    f.api
        .controller
        .routes
        .upsert(&ModelRoute {
            key: card.clone(),
            project_id: Some(f.project.clone()),
            primary: ModelTarget {
                provider_id: broken.id,
                model: "test-model".into(),
            },
            fallbacks: vec![],
        })
        .unwrap();
    f.api
        .controller
        .overrides
        .set(
            &ExecutionOverride {
                card_id: card.clone(),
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
                auto_max_attempts: 1,
                max_turns: None,
                unlimited_run_budget: Some(true),
                base_branch: None,
                revision: 0,
            },
            0,
            &f.api.controller.agents.global().unwrap(),
        )
        .unwrap();
    f.sweep();
    f.wait_for(&card, CardStatus::Blocked);
    // The circuit breaker blocks the card again after the run ends. Wait for
    // it, so the unblock below is not undone by it.
    let deadline = Instant::now() + TEST_WAIT;
    while !f
        .api
        .controller
        .board
        .blocks(&card)
        .unwrap()
        .iter()
        .any(|block| block.reason.contains("circuit breaker"))
    {
        assert!(Instant::now() < deadline, "no circuit breaker block");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(f.api.controller.board.attempts(&card).unwrap().len(), 1);
    // The operator returns it to Ready. One failed run reached the limit of 1.
    f.api.controller.board.unblock_card(&card).unwrap();
    assert_eq!(f.status(&card), CardStatus::Ready);
    f.sweep();
    f.settle();
    assert_eq!(f.status(&card), CardStatus::Ready);
    assert_eq!(f.api.controller.board.attempts(&card).unwrap().len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    // Raising the limit and fixing the route lets the same card run.
    f.route(&card);
    let mut saved = f.api.controller.overrides.get(&card).unwrap().unwrap();
    let revision = saved.revision;
    saved.auto_max_attempts = 2;
    f.api
        .controller
        .overrides
        .set(&saved, revision, &f.api.controller.agents.global().unwrap())
        .unwrap();
    f.sweep();
    f.wait_for(&card, CardStatus::Review);
    assert_eq!(f.api.controller.board.attempts(&card).unwrap().len(), 2);
}

#[test]
fn two_ready_cards_on_one_checkout_run_one_at_a_time_in_priority_order() {
    let mut f = Fixture::new(2);
    let gate = Gate::closed();
    // No edits: the first card leaves nothing in the checkout.
    let calls = f.provider(gate.clone(), false);
    let later = f.ready_card("Lower priority", 1);
    let first = f.ready_card("Higher priority", 5);
    f.sweep();
    let deadline = Instant::now() + TEST_WAIT;
    while calls.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    f.settle();
    // The higher priority card holds the checkout while its model waits.
    assert_eq!(f.status(&first), CardStatus::Running);
    assert_eq!(f.status(&later), CardStatus::Ready);
    assert!(f.api.controller.board.attempts(&later).unwrap().is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // More passes do not start it either.
    f.sweep();
    f.settle();
    assert_eq!(f.status(&later), CardStatus::Ready);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    gate.release();
    f.wait_until(&first, |status| status != CardStatus::Running);
    // The board records the terminal status before the worker drops its
    // checkout guard. Drive the server's periodic sweeps until admission.
    f.wait_until(&later, |status| {
        if status == CardStatus::Ready {
            f.sweep();
            return false;
        }
        true
    });
    assert_eq!(f.api.controller.board.attempts(&later).unwrap().len(), 1);
}

#[test]
fn a_card_that_waits_for_another_cards_unpublished_edits_is_not_failed() {
    let mut f = Fixture::new(2);
    let calls = f.provider(Gate::open(), true);
    let later = f.ready_card("Lower priority", 1);
    let first = f.ready_card("Higher priority", 5);
    f.sweep();
    f.wait_for(&first, CardStatus::Review);
    f.sweep();
    f.settle();
    // The first card left unpublished edits in the shared checkout, so the
    // second card keeps waiting. That is a wait, not a failure.
    assert_eq!(f.status(&later), CardStatus::Ready);
    assert!(f.api.controller.board.attempts(&later).unwrap().is_empty());
    let events = f.api.controller.board.events(&later).unwrap();
    assert!(
        events
            .iter()
            .all(|event| !event.kind.starts_with("auto_dispatch.")),
        "{events:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

fn plan_json() -> Value {
    answer(
        &json!({"steps":["Change the sum"],"files":["app.rs"],"checks":["test -f app.rs"]})
            .to_string(),
    )
}

#[test]
fn approving_a_plan_without_running_holds_the_card_until_the_operator_runs_it() {
    let mut f = Fixture::new(1);
    f.settings("PATCH", json!({"plan_mode": true}), 200);
    // Request 0 plans. Later requests edit, then answer.
    let calls = f.provider_for_plan();
    let card = f.ready_card("Planned change", 1);
    let (status, outcome) = f.call("POST", &format!("/api/cards/{card}/auto-run"), json!({}));
    assert_eq!(status, 200, "{outcome}");
    assert_eq!(outcome["card_state"], "plan_ready", "{outcome}");
    let revision =
        f.call("GET", &format!("/api/cards/{card}"), Value::Null).1["plan"]["revision"].clone();
    let (status, body) = f.call(
        "POST",
        &format!("/api/cards/{card}/plan/approve"),
        json!({"revision": revision, "run": false}),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(f.status(&card), CardStatus::Ready);
    let shown = f.call("GET", &format!("/api/cards/{card}"), Value::Null).1;
    assert_eq!(shown["auto_dispatch_hold"], true, "{shown}");
    let before = calls.load(Ordering::SeqCst);
    f.sweep();
    f.settle();
    assert_eq!(f.status(&card), CardStatus::Ready);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        before,
        "the sweep started a held card"
    );
    // The operator runs it. The hold ends.
    let (status, outcome) = f.call("POST", &format!("/api/cards/{card}/auto-run"), json!({}));
    assert_eq!(status, 200, "{outcome}");
    f.wait_until(&card, |status| status == CardStatus::Review);
    let shown = f.call("GET", &format!("/api/cards/{card}"), Value::Null).1;
    assert!(
        shown.get("auto_dispatch_hold").is_none_or(|v| v == false),
        "{shown}"
    );
}

#[test]
fn releasing_a_running_card_holds_it_and_the_sweep_does_not_start_it_again() {
    let mut f = Fixture::new(1);
    let gate = Gate::closed();
    let calls = f.provider(gate.clone(), true);
    let card = f.ready_card("Released change", 1);
    f.sweep();
    f.wait_until(&card, |status| status == CardStatus::Running);
    let (status, body) = f.call("POST", &format!("/api/cards/{card}/release"), json!({}));
    assert_eq!(status, 200, "{body}");
    assert_eq!(f.status(&card), CardStatus::Ready);
    assert_eq!(body["auto_dispatch_hold"], true, "{body}");
    gate.release();
    f.settle();
    let attempts = f.api.controller.board.attempts(&card).unwrap().len();
    let before = calls.load(Ordering::SeqCst);
    f.sweep();
    f.settle();
    assert_eq!(
        f.api.controller.board.attempts(&card).unwrap().len(),
        attempts
    );
    assert_eq!(calls.load(Ordering::SeqCst), before);
    assert_eq!(f.status(&card), CardStatus::Ready);
}

/// A worker whose edit names an `old_string` that is not in the file gets a
/// recoverable workspace error (wrong edit target, not a dead endpoint). The
/// run must return that error to the model so it can re-target and finish,
/// bounded by the turn limit, instead of ending the whole run on one miss.
#[test]
fn varied_inspections_restart_the_checkpoint_after_an_edit() {
    let mut f = Fixture::new(1);
    let checkpoint = Arc::new(AtomicUsize::new(0));
    let seen = checkpoint.clone();
    let calls = f.scripted_provider(Gate::open(), move |n, body| {
        if body.contains("16 inspection turns since the last edit") {
            seen.fetch_add(1, Ordering::SeqCst);
        }
        match n {
            3 => edit(),
            0..=19 => json!({"choices":[{"message":{"tool_calls":[{"id":format!("inspect-{n}"),"type":"function",
                "function":{"name":"glob","arguments":json!({"pattern":format!("file-{n}*")}).to_string()}}]}}]}),
            _ => answer("Updated app.rs."),
        }
    });
    let card = f.ready_card("Implement the change in app.rs", 1);
    f.sweep();
    f.wait_for(&card, CardStatus::Review);
    assert_eq!(calls.load(Ordering::SeqCst), 21);
    assert_eq!(checkpoint.load(Ordering::SeqCst), 1);
}

#[test]
fn varied_inspections_prompt_implementation_before_the_turn_limit() {
    let mut f = Fixture::new(1);
    let checkpoint = Arc::new(AtomicUsize::new(0));
    let seen = checkpoint.clone();
    let calls = f.scripted_provider(Gate::open(), move |n, body| match n {
        0..=15 => json!({"choices":[{"message":{"tool_calls":[{"id":format!("inspect-{n}"),"type":"function",
            "function":{"name":"glob","arguments":json!({"pattern":format!("file-{n}*")}).to_string()}}]}}]}),
        16 => {
            let request: Value = serde_json::from_str(body).unwrap();
            for message in request["messages"].as_array().unwrap() {
                if message["role"] == "user" && message["content"].as_str()
                    .is_some_and(|text| text.contains("16 inspection turns") && text.contains("attributed_edit")) {
                    seen.fetch_add(1, Ordering::SeqCst);
                }
            }
            edit()
        }
        _ => answer("Updated the fixture."),
    });
    let card = f.ready_card("Implement the change in app.rs", 1);
    f.sweep();
    f.wait_for(&card, CardStatus::Review);
    assert_eq!(calls.load(Ordering::SeqCst), 18);
    assert_eq!(checkpoint.load(Ordering::SeqCst), 1);
}

#[test]
fn a_worker_corrects_an_unknown_write_without_executing_it() {
    check_unknown_write("write");
}

#[test]
fn a_worker_corrects_an_unknown_write_file_without_executing_it() {
    check_unknown_write("write_file");
}

fn check_unknown_write(name: &'static str) {
    let mut f = Fixture::new(1);
    let calls = f.scripted_provider(Gate::open(), move |n, body| match n {
        0 => json!({"choices":[{"message":{"tool_calls":[{"id":"wrong","type":"function",
            "function":{"name":name,"arguments":json!({"path":"app.rs","content":"wrong"}).to_string()}}]}}]}),
        1 => {
            assert!(body.contains(&format!("{name} is unavailable. Use attributed_edit")));
            edit()
        }
        _ => answer("Updated app.rs."),
    });
    let card = f.ready_card("Implement the change in app.rs", 1);
    f.sweep();
    f.wait_until(&card, |s| {
        matches!(s, CardStatus::Blocked | CardStatus::Review)
    });
    assert_eq!(f.status(&card), CardStatus::Review);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test]
fn a_worker_can_correct_an_absolute_read_without_accessing_the_file() {
    let mut f = Fixture::new(1);
    let outside = Controller::scratch("outside-read").join("notes.txt");
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    std::fs::write(&outside, "outside-read-sentinel").unwrap();
    let path = outside.clone();
    let calls = f.scripted_provider(Gate::open(), move |n, body| match n {
        0 => json!({"choices":[{"message":{"tool_calls":[{"id":"absolute","type":"function",
            "function":{"name":"read","arguments":json!({"path":path}).to_string()}}]}}]}),
        1 => {
            assert!(body.contains("\"role\":\"tool\"") && body.contains("project-relative"));
            assert!(!body.contains("outside-read-sentinel"));
            edit()
        }
        _ => answer("Updated app.rs."),
    });
    let card = f.ready_card("Correct an absolute read", 1);
    f.sweep();
    f.wait_until(&card, |s| {
        matches!(s, CardStatus::Review | CardStatus::Blocked)
    });
    std::fs::remove_file(outside).unwrap();
    assert_eq!(f.status(&card), CardStatus::Review);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test]
fn a_worker_can_correct_a_missing_read_in_the_same_run() {
    let mut f = Fixture::new(1);
    let calls = f.scripted_provider(Gate::open(), |n, body| match n {
        0 => json!({"choices":[{"message":{"tool_calls":[{"id":"miss","type":"function",
            "function":{"name":"read","arguments":json!({"path":"live_status.rs"}).to_string()}}]}}]}),
        1 => {
            assert!(body.contains("\"role\":\"tool\"") && body.contains("file not found: live_status.rs"));
            edit()
        }
        _ => answer("Updated app.rs."),
    });
    let card = f.ready_card("Correct a missing read", 1);
    f.sweep();
    f.wait_for(&card, CardStatus::Review);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test]
fn a_worker_recovers_from_a_mistargeted_edit_instead_of_failing_the_run() {
    let mut f = Fixture::new(1);
    // Request 0: an edit whose old_string is absent. Once the error returns as
    // a tool result (the next request carries a "tool" role), a correct edit;
    // then the answer. If the miss ended the run, the card would block and the
    // good edit and answer would never be requested.
    let calls = f.scripted_provider(Gate::open(), |n, body| {
        if n == 0 {
            edit_with("miss-1", "no such text", "x")
        } else if n == 1 {
            // The retry request must carry the miss back to the model as a tool
            // result; only then does the worker re-target. This asserts the
            // model saw the error, so the recovery is real, not a skipped edit.
            assert!(
                body.contains("\"role\":\"tool\"") && body.contains("old_string was not found"),
                "the second request did not carry the edit error back to the model: {body}"
            );
            edit()
        } else {
            answer("Recovered and updated the fixture.")
        }
    });
    let card = f.ready_card("Mistargeted edit", 1);
    f.sweep();
    f.wait_for(&card, CardStatus::Review);
    // Exactly three requests: the missed edit, the corrected edit, the answer.
    // A run that ended on the miss would stop at one.
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "the worker did not retry the edit miss exactly once before answering"
    );
}
