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
        let deadline = Instant::now() + Duration::from_secs(30);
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
                base_branch: None,
                revision: 0,
            },
            0,
            &f.api.controller.agents.global().unwrap(),
        )
        .unwrap();
    f.sweep();
    f.wait_for(&card, CardStatus::Blocked);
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
    f.sweep();
    f.wait_until(&later, |status| status != CardStatus::Ready);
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
