//! Session unknown outcome state: a run that panics must leave its session
//! in `unknown` (an operator reconciles; never replayed automatically), not
//! `running` forever.

use harness::agent::{
    AgentLoop, InferenceRouter, ModelAdapter, ModelMessage, ModelResponse, ProjectPolicy,
    RunOptions,
};
use harness::controller::Controller;
use harness::sessions::{SessionRegistry, SessionStatus};
use harness::tools::{ToolContext, ToolRegistry, ToolServices};
use std::sync::Arc;

/// An adapter whose inference panics, simulating a model/client crash.
struct PanickingModel;

impl ModelAdapter for PanickingModel {
    fn route(&self) -> harness::agent::InferenceRoute {
        harness::agent::InferenceRoute::Scripted
    }

    fn infer(
        &self,
        _messages: &[ModelMessage],
    ) -> Result<ModelResponse, harness::agent::AgentError> {
        panic!("model exploded mid-inference");
    }
}

#[test]
fn a_panicking_run_marks_the_session_unknown_not_running() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m48-panic"), 1).unwrap());
    let sessions = SessionRegistry::open_in_memory().unwrap();
    let session = sessions
        .create("worker", "project-x", "panic probe")
        .unwrap();

    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(PanickingModel)]),
        ToolRegistry::builtins(),
    );
    let dir = harness::types::scratch_root().join(format!("m48-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let ctx = ToolContext {
        root: dir.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(dir.clone())),
        card_id: "card-panic".to_string(),
        owner: "tester".to_string(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    };
    let options = RunOptions {
        sessions: Some(&sessions),
        session_id: Some(session.id.as_str()),
        ..RunOptions::default()
    };
    let result = loop_.run_with(
        &"goal".to_string(),
        ProjectPolicy::scripted(),
        &ctx,
        options,
    );
    assert!(result.is_err(), "the panicking run reports failure");

    // The session is unknown, not running: reconciliation is explicit.
    let status = sessions.get(&session.id).unwrap().unwrap().status;
    assert_eq!(status, SessionStatus::Unknown, "{status:?}");

    // Only a terminal decision reconciles it.
    sessions
        .reconcile(&session.id, SessionStatus::Failed)
        .unwrap();
    let status = sessions.get(&session.id).unwrap().unwrap().status;
    assert_eq!(status, SessionStatus::Failed);
}

fn parsed(body: &str) -> serde_json::Value {
    serde_json::from_str(body).unwrap_or(serde_json::Value::Null)
}

#[test]
fn search_route_decodes_the_needle_and_reconcile_refuses_unknown_statuses() {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("m48-api"), 1).unwrap());
    let api = harness::server::Api::new(controller);
    let (status, body) = api.handle("GET", "/api/sessions/search?project=p&q=fix%20login", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(parsed(&body).as_array().unwrap().len(), 0);

    let (status, body) = api.handle(
        "POST",
        "/api/sessions/ses-x/reconcile",
        "{\"status\": \"running\"}",
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("completed, failed or stopped"),
        "an unrecognized status is refused: {body}"
    );
}

/// Reopening the controller marks sessions that cannot be live as unknown:
/// card runs and sessions of a missing project. Chat sessions stay open.
#[test]
fn startup_marks_orphan_sessions_unknown() {
    use harness::sessions::SessionStatus;
    let dir = Controller::scratch("m48-startup");
    let (chat, card_run, orphan) = {
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        let project = controller.board.create_project("demo").unwrap();
        let card = controller
            .board
            .create_card(&project.id, "work", "body", 3, &[])
            .unwrap();
        let chat = controller
            .sessions
            .create("orchestrator", &project.id, "Operator chat")
            .unwrap();
        let card_run = controller
            .sessions
            .create("worker", &project.id, "work")
            .unwrap();
        controller
            .sessions
            .link_card(&card.id, &card_run.id)
            .unwrap();
        let orphan = controller
            .sessions
            .create("coder", "no-such-project", "inspect new API")
            .unwrap();
        (chat.id, card_run.id, orphan.id)
    };
    let controller = Controller::open_fixture(&dir, 1).unwrap();
    let status = |id: &str| controller.sessions.get(id).unwrap().unwrap().status;
    assert_eq!(status(&chat), SessionStatus::Running, "chat stays open");
    assert_eq!(status(&card_run), SessionStatus::Unknown);
    assert_eq!(status(&orphan), SessionStatus::Unknown);
}
