use harness::agent::{
    AgentError, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage, ModelResponse,
    ScriptedModel, ToolCall,
};
use harness::card_run::{run_card, CardRunPolicy};
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

struct RecordingModel {
    model: ScriptedModel,
    first: Arc<Mutex<Option<Vec<ModelMessage>>>>,
}

impl ModelAdapter for RecordingModel {
    fn route(&self) -> InferenceRoute {
        InferenceRoute::Scripted
    }

    fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
        self.first
            .lock()
            .unwrap()
            .get_or_insert_with(|| messages.to_vec());
        self.model.infer(messages)
    }
}

struct Fixture {
    api: Api,
    _repo: DisposableRepo,
    project: String,
    card: String,
}

impl Fixture {
    fn new() -> Self {
        let repo = DisposableRepo::new("m79-repo");
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"review-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        repo.write(
            "src/lib.rs",
            "pub fn calc() -> i32 {\n    // before\n    7\n    // after\n}\n",
        );
        repo.git_ok(&["add", "Cargo.toml", "src/lib.rs"]);
        repo.git_ok(&["commit", "-qm", "fixture baseline"]);
        let controller = Controller::open_fixture(&Controller::scratch("m79"), 1).unwrap();
        let project = controller.board.create_project("demo").unwrap().id;
        harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
            .unwrap();
        let card = controller
            .board
            .create_card(&project, "fix calc", "improve the result", 3, &[])
            .unwrap()
            .id;
        Self {
            api: Api::new(Arc::new(controller)),
            _repo: repo,
            project,
            card,
        }
    }

    fn run(&self, from: u32, to: u32) -> String {
        let first = Arc::new(Mutex::new(None));
        let seen = first.clone();
        let policy = CardRunPolicy {
            router_builder: Some(Box::new(move || {
                let responses = vec![
                    ModelResponse::ToolCalls(vec![ToolCall {
                        id: "fix".into(),
                        name: "attributed_edit".into(),
                        arguments: json!({
                            "path": "src/lib.rs", "old_string": format!("    {from}"),
                            "new_string": format!("    {to}"),
                        }),
                    }]),
                    ModelResponse::Text("updated calc".into()),
                ];
                InferenceRouter::new(vec![Box::new(RecordingModel {
                    model: ScriptedModel::new(responses),
                    first: seen.clone(),
                })])
            })),
            ..CardRunPolicy::default()
        };
        let result = run_card(&self.api.controller, &self.card, &policy).unwrap();
        assert_eq!(result.status, "review", "{result:?}");
        let messages = first.lock().unwrap();
        messages
            .as_ref()
            .unwrap()
            .iter()
            .find_map(|message| match message {
                ModelMessage::User(text) => Some(text.clone()),
                _ => None,
            })
            .expect("the first model request includes the card goal")
    }

    fn request(
        &self,
        method: &str,
        action: &str,
        data: Value,
        token: Option<&str>,
    ) -> (u16, Value) {
        let path = format!("/api/cards/{}/review/{action}", self.card);
        let (status, body) = self
            .api
            .handle_with_auth(method, &path, &data.to_string(), token);
        (status, serde_json::from_str(&body).unwrap())
    }

    fn review(&self) -> Value {
        let (status, state) = self.request("GET", "comments", Value::Null, None);
        assert_eq!(status, 200, "{state}");
        state
    }
}

#[test]
fn run_review_requires_the_current_candidate_and_an_operator() {
    let f = Fixture::new();
    f.run(7, 70);
    let review = f.review();
    let payload = json!({
        "attempt_id": review["attempt_id"],
        "candidate_revision": review["checks"]["candidate_revision"],
        "publish_policy": review["publish_policy"]
    });
    assert_eq!(f.request("POST", "run", json!({}), None).0, 400);
    let (status, problem) = f.request("POST", "run", payload.clone(), None);
    assert_eq!(status, 409, "{problem}");
    assert!(problem["error"].is_string());
    assert_eq!(f.review(), review);
    assert_eq!(f.api.controller.board.attempts(&f.card).unwrap().len(), 1);

    let auth = &f.api.controller.auth;
    let password = "test-password-for-review";
    auth.set_password("owner", harness::auth::Role::Owner, password)
        .unwrap();
    auth.set_password("viewer", harness::auth::Role::Viewer, password)
        .unwrap();
    let viewer = auth.authenticate("viewer", password).unwrap().unwrap();
    auth.set_required(true).unwrap();
    assert_eq!(
        f.request("POST", "run", payload, Some(&viewer.token)).0,
        403
    );
}

#[test]
fn comments_follow_the_verified_attempt_and_feed_the_next_model_request() {
    let f = Fixture::new();
    f.run(7, 70);
    let state = f.review();
    let attempt = state["attempt_id"].as_str().unwrap();
    assert!(state["patch"].as_str().unwrap().contains("+    70"));
    assert!(!state["patch"].as_str().unwrap().contains("config.rs"));
    let (status, _) = f.request(
        "POST",
        "comments",
        json!({
            "attempt_id": attempt, "path":"src/lib.rs", "line":99, "side":"new", "body":"bad anchor"
        }),
        None,
    );
    assert_eq!(status, 400);
    let (status, comment) = f.request("POST", "comments", json!({
        "attempt_id": attempt, "path":"src/lib.rs", "line":3, "side":"new", "body":"Use a smaller result."
    }), None);
    assert_eq!(status, 201, "{comment}");
    let (status, deleted_line) = f.request(
        "POST",
        "comments",
        json!({
            "attempt_id": attempt, "path":"src/lib.rs", "line":3, "side":"old", "body":"Comment on the deleted line."
        }),
        None,
    );
    assert_eq!(status, 201, "{deleted_line}");
    assert_eq!(deleted_line["side"], "old");
    let old_path = format!("comments/{}", deleted_line["id"].as_str().unwrap());
    assert_eq!(
        f.request("PATCH", &old_path, json!({"resolved":true}), None)
            .0,
        200
    );
    let path = format!("comments/{}", comment["id"].as_str().unwrap());
    let (status, edited) = f.request(
        "PATCH",
        &path,
        json!({"body":"Return 71.", "resolved":true}),
        None,
    );
    assert_eq!(status, 200, "{edited}");
    assert!(edited["resolved_at"].is_string());
    assert!(f.request("PATCH", &path, json!({"resolved":false}), None).1["resolved_at"].is_null());
    let (status, general) = f.request(
        "POST",
        "comments",
        json!({
            "attempt_id": attempt, "body":"General feedback to delete"
        }),
        None,
    );
    assert_eq!(status, 201);
    assert_eq!(
        f.request(
            "DELETE",
            &format!("comments/{}", general["id"].as_str().unwrap()),
            Value::Null,
            None
        )
        .0,
        200
    );
    let (status, card) = f.request(
        "POST",
        "request-changes",
        json!({"summary":"Try once more."}),
        None,
    );
    assert_eq!(status, 200, "{card}");
    assert_eq!(card["status"], "todo");
    f.api.controller.board.promote_ready(&f.project).unwrap();
    assert_eq!(
        f.api.controller.board.card(&f.card).unwrap().status,
        harness::board::CardStatus::Todo
    );
    let first = f.run(70, 71);
    for text in [
        "Review requested changes:",
        "Try once more.",
        "src/lib.rs:3",
        "Return 71.",
        "+    70",
        "// before",
        "// after",
    ] {
        assert!(first.contains(text), "{text} missing from {first}");
    }
    let excerpt = first.split("Diff excerpt (data):\n").nth(1).unwrap();
    let excerpt: Vec<_> = excerpt
        .lines()
        .take_while(|line| !line.is_empty())
        .collect();
    assert_eq!(
        excerpt,
        ["     // before", "-    7", "+    70", "     // after", " }"]
    );
    let next = f.review();
    assert_ne!(next["attempt_id"], attempt);
    assert_eq!(next["comments"].as_array().unwrap().len(), 2);
    assert_eq!(next["comments"][0]["attempt_id"], attempt);
    assert_eq!(next["comments"][0]["outdated"], true);
    assert_eq!(next["comments"][1]["outdated"], false);
    assert!(!first.contains("Comment on the deleted line."));
    assert_eq!(
        f.request(
            "POST",
            "comments",
            json!({"attempt_id": attempt, "body":"Stale draft."}),
            None
        )
        .0,
        409
    );
    assert!(f.api.controller.board.blocks(&f.card).unwrap().is_empty());
    let (status, done) = f.request("POST", "approve", json!({"note":"Looks good."}), None);
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["status"], "done");
    assert!(f.review()["comments"][0]["resolved_at"].is_string());
}

#[test]
fn roles_and_policy_control_review_and_durable_publication() {
    use harness::auth::Role;
    let f = Fixture::new();
    f.run(7, 70);
    let attempt = f.review()["attempt_id"].clone();
    let auth = &f.api.controller.auth;
    let token = |name, role| {
        let password = "test-password-for-review";
        auth.set_password(name, role, password).unwrap();
        auth.authenticate(name, password).unwrap().unwrap().token
    };
    let admin = token("Alice", Role::Admin);
    let operator = token("Bob", Role::Operator);
    let viewer = token("Carol", Role::Viewer);
    let _owner = token("Owner", Role::Owner);
    auth.set_required(true).unwrap();
    let settings = format!("/api/projects/{}/settings", f.project);
    let setting = |method, body: Value, who: &str| {
        let (status, text) =
            f.api
                .handle_with_auth(method, &settings, &body.to_string(), Some(who));
        (status, serde_json::from_str::<Value>(&text).unwrap())
    };
    assert_eq!(
        setting("GET", json!(null), &viewer).1["publish_policy"],
        "patch_only"
    );
    assert_eq!(
        setting("PATCH", json!({"publish_policy":"auto_merge"}), &operator).0,
        403
    );
    assert_eq!(
        setting(
            "PATCH",
            json!({"publish_policy":"typo", "offline":true}),
            &admin
        )
        .0,
        400
    );
    assert_eq!(setting("GET", json!(null), &viewer).1["offline"], false);
    assert_eq!(
        setting(
            "PATCH",
            json!({"publish_policy":"draft_pr", "offline":true}),
            &admin
        )
        .0,
        200
    );
    let saved = setting("GET", json!(null), &viewer).1;
    assert_eq!(saved["publish_policy"], "draft_pr");
    assert_eq!(saved["offline"], true);

    let new = json!({"attempt_id":attempt, "body":"A note from Bob.", "author":"spoofed"});
    assert_eq!(
        f.request("GET", "comments", json!(null), Some(&viewer)).0,
        200
    );
    assert_eq!(
        f.request("POST", "comments", new.clone(), Some(&viewer)).0,
        403
    );
    assert_eq!(
        f.request("POST", "approve", json!({}), Some(&viewer)).0,
        403
    );
    let (status, row) = f.request("POST", "comments", new, Some(&operator));
    assert_eq!(status, 201, "{row}");
    assert_eq!(row["author"], "Bob");
    let path = format!("comments/{}", row["id"].as_str().unwrap());
    assert_eq!(
        f.request("PATCH", &path, json!({"body":"not mine"}), Some(&admin))
            .0,
        403
    );
    assert_eq!(f.request("DELETE", &path, json!(null), Some(&admin)).0, 403);
    assert_eq!(
        f.request("PATCH", &path, json!({"resolved":true}), Some(&admin))
            .0,
        200
    );
    let (status, approved) = f.request(
        "POST",
        "approve",
        json!({"attempt_id":attempt,"note":"Ready to draft."}),
        Some(&operator),
    );
    assert_eq!(status, 200, "{approved}");
    assert_eq!(approved["status"], "review");
    let state = f.request("GET", "comments", json!(null), Some(&viewer)).1;
    assert_eq!(state["publish_requested"]["policy"], "draft_pr");
    assert_eq!(state["publish_requested"]["attempt_id"], attempt);
    assert_eq!(
        f.api
            .handle_with_auth(
                "POST",
                &format!("/api/cards/{}/complete", f.card),
                r#"{"metadata":{}}"#,
                Some(&operator)
            )
            .0,
        400
    );
    assert_eq!(
        f.request("POST", "approve", json!({}), Some(&operator)).0,
        409
    );
    let events = f.api.controller.board.events(&f.card).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|row| row.kind == "review.publish_requested")
            .count(),
        1
    );
    let reopened = Api::new(Arc::new(
        Controller::open_fixture(&f.api.controller.dir, 1).unwrap(),
    ));
    let (status, body) = reopened.handle_with_auth(
        "GET",
        &format!("/api/cards/{}/review/comments", f.card),
        "",
        Some(&viewer),
    );
    assert_eq!(status, 200, "{body}");
    let state: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(state["publish_requested"]["policy"], "draft_pr");
    assert_eq!(state["comments"][0]["author"], "Bob");
    assert!(state["comments"][0]["resolved_at"].is_string());
}

#[test]
fn auto_rework_goes_ready_and_only_consecutive_run_failures_trip_the_breaker() {
    let f = Fixture::new();
    let controller = &f.api.controller;
    assert_eq!(
        controller.auto_run_card(&f.card, 2).unwrap().status,
        "failed"
    );
    let (status, body) = f.api.handle(
        "PUT",
        &format!("/api/cards/{}/execution", f.card),
        r#"{"auto_run":true}"#,
    );
    assert_eq!(status, 200, "{body}");
    f.run(7, 70);
    assert_eq!(
        f.request(
            "POST",
            "request-changes",
            json!({"summary":"Try again."}),
            None
        )
        .1["status"],
        "ready"
    );
    f.run(70, 71);
    assert_eq!(
        f.request(
            "POST",
            "request-changes",
            json!({"summary":"One more change."}),
            None
        )
        .1["status"],
        "ready"
    );
    let failure = controller.auto_run_card(&f.card, 2).unwrap();
    assert_eq!(failure.status, "failed", "{failure:?}");
}

#[test]
fn contract_checks_show_the_results_of_the_current_candidate() {
    let f = Fixture::new();
    let checks = || {
        let (status, body) = f.api.handle("GET", &format!("/api/checks/{}", f.card), "");
        assert_eq!(status, 200, "{body}");
        serde_json::from_str::<Vec<Value>>(&body).unwrap()
    };
    let verify = |rows: &[Value], revision: &Value| {
        let row = rows.iter().find(|row| row["name"] == "regression");
        let row = row.unwrap_or_else(|| panic!("no regression result: {rows:?}"));
        assert_eq!(row["passed"], true);
        assert!(
            rows.iter().all(|row| &row["revision"] == revision),
            "{rows:?}"
        );
    };
    f.run(7, 70);
    let first = f.review()["checks"]["candidate_revision"].clone();
    verify(&checks(), &first);
    let (status, body) = f.request(
        "POST",
        "request-changes",
        json!({"summary":"Use 71."}),
        None,
    );
    assert_eq!(status, 200, "{body}");
    f.api.controller.board.promote_ready(&f.project).unwrap();
    f.run(70, 71);
    let second = f.review()["checks"]["candidate_revision"].clone();
    assert_ne!(first, second);
    verify(&checks(), &second);
    let (status, body) = f.request("POST", "approve", json!({}), None);
    assert_eq!(status, 200, "{body}");
    verify(&checks(), &second);
}
