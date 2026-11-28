//! Controller HTTP API. The web board and the CLI use the same operations;
//! the handler is a plain function so parity can be tested without a socket.

use crate::controller::Controller;
use crate::dispatch::Decision;
use crate::verifier::CheckOutcome;
use serde_json::{json, Value};
use std::io::Cursor;
use std::sync::Arc;
use tiny_http::{Header, Method, Response, StatusCode};

pub struct Api {
    pub controller: Arc<Controller>,
}

impl Api {
    pub fn new(controller: Arc<Controller>) -> Self {
        Self { controller }
    }

    /// Handle one API call. Returns (status, JSON body).
    pub fn handle(&self, method: &str, path: &str, body: &str) -> (u16, String) {
        let route = path.split('?').next().unwrap_or(path);
        let parts: Vec<&str> = route.trim_matches('/').split('/').collect();
        match (method, parts.as_slice()) {
            ("GET", ["api", "health"]) => ok(json!({"status": "ok"})),
            ("POST", ["api", "projects"]) => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(v) => v,
                    Err(_) => return bad("invalid JSON"),
                };
                let name = payload["name"].as_str().unwrap_or("");
                match self.controller.board.create_project(name) {
                    Ok(project) => (
                        201,
                        serde_json::to_string(&project).unwrap_or_default(),
                    ),
                    Err(err) => bad(&err.to_string()),
                }
            }
            ("GET", ["api", "projects"]) => ok(json!([])),
            ("GET", ["api", "projects", project_id, "cards"]) => {
                match self.controller.board.cards(project_id) {
                    Ok(cards) => ok(json!(cards)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            ("POST", ["api", "projects", project_id, "cards"]) => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(v) => v,
                    Err(_) => return bad("invalid JSON"),
                };
                let title = payload["title"].as_str().unwrap_or("");
                let body_text = payload["body"].as_str().unwrap_or("");
                let priority = payload["priority"].as_i64().unwrap_or(0) as i32;
                let deps: Vec<String> = payload["dependencies"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let dep_refs: Vec<&str> = deps.iter().map(String::as_str).collect();
                match self
                    .controller
                    .board
                    .create_card(project_id, title, body_text, priority, &dep_refs)
                {
                    Ok(card) => (201, serde_json::to_string(&card).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            ("GET", ["api", "cards", card_id]) => {
                // Polling must not write an inspect event on every refresh.
                match self.controller.board.card(card_id) {
                    Ok(card) => ok(json!(card)),
                    Err(err) => not_found(&err.to_string()),
                }
            }
            ("POST", ["api", "cards", card_id, "inspect"]) => {
                match self.controller.board.inspect(card_id) {
                    Ok(card) => ok(json!(card)),
                    Err(err) => not_found(&err.to_string()),
                }
            }
            ("POST", ["api", "cards", card_id, action]) => self.card_action(card_id, action),
            ("GET", ["api", "cards", card_id, "events"]) => {
                match self.controller.board.events(card_id) {
                    Ok(events) => ok(json!(events)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            ("GET", ["api", "cards", card_id, "attempts"]) => {
                match self.controller.board.attempts(card_id) {
                    Ok(attempts) => ok(json!(attempts)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            ("POST", ["api", "tick"]) => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let project_id = payload["project_id"].as_str().unwrap_or("");
                match self.controller.tick(project_id) {
                    Ok(report) => ok(json!(report)),
                    Err(err) => bad(&err),
                }
            }
            ("GET", ["api", "board"]) => {
                let project_id = crate::server::query_param(path, "project").unwrap_or_default();
                let cards = self.controller.board.cards(&project_id).unwrap_or_default();
                let decisions: Vec<Value> = self
                    .controller
                    .dispatcher
                    .plan(&project_id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|d| match d {
                        Decision::Reserved { card_id, .. } => {
                            json!({"card_id": card_id, "decision": "reserved"})
                        }
                        Decision::Waiting { card_id, reason } => {
                            json!({"card_id": card_id, "decision": "waiting", "reason": format!("{reason:?}")})
                        }
                    })
                    .collect();
                ok(json!({"cards": cards, "decisions": decisions}))
            }
            ("GET", ["api", "projects", project_id, "settings"]) => ok(json!({
                "project_id": project_id,
                "policy": "draft_pr_mr",
                "enforced_by": "controller"
            })),
            ("GET", ["api", "cards", card_id, "workspace"]) => ok(json!({
                "card_id": card_id,
                "file_owner": Value::Null,
                "mode": "shared_tree"
            })),
            ("GET", ["api", "cards", card_id, "budget"]) => {
                match self.controller.budgets.status(card_id) {
                    Ok(status) => ok(json!({"card_id": card_id, "status": format!("{status:?}")})),
                    Err(_) => ok(json!({"card_id": card_id, "status": "unavailable"})),
                }
            }
            ("GET", ["api", "cards", card_id, "patch"]) => {
                match self.controller.journal.recover(card_id) {
                    Ok(state) => ok(json!(state.patch)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            ("GET", ["api", "checks", card_id]) => {
                // A missing check is never reported as passed: absent rows
                // produce an empty list, not a synthetic pass.
                match self.controller.journal.recover(card_id) {
                    Ok(state) => ok(json!(state.checks)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            _ => (404, json!({"error": "not found"}).to_string()),
        }
    }

    fn card_action(&self, card_id: &str, action: &str) -> (u16, String) {
        let result = match action {
            "ready" => self.controller.board.ready(card_id),
            "pause" => self.controller.board.pause(card_id),
            "cancel" => self.controller.board.cancel(card_id),
            "resume" => self.controller.board.resume(card_id),
            "review" => self.controller.board.request_review(card_id),
            "done" => self.controller.board.mark_done(card_id),
            _ => return bad("unknown action"),
        };
        match result {
            Ok(card) => ok(json!(card)),
            Err(err) => bad(&err.to_string()),
        }
    }

    /// Serve HTTP until the process is stopped. Used by the single-host
    /// deployment in M8.
    pub fn serve(&self, addr: &str) -> Result<(), String> {
        let server = tiny_http::Server::http(addr).map_err(|e| e.to_string())?;
        for mut request in server.incoming_requests() {
            let method = format!("{:?}", request.method()).to_uppercase();
            let path = request.url().to_string();
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let (status, text) = self.handle(&method, &path, &body);
            let response = Response::from_string(text)
                .with_status_code(StatusCode(status))
                .with_header(
                    Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap(),
                );
            let _ = request.respond(response);
        }
        Ok(())
    }
}

fn query_param(path: &str, key: &str) -> Option<String> {
    let query = path.split_once('?')?.1;
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.to_string())
}

fn ok(value: Value) -> (u16, String) {
    (200, value.to_string())
}

fn bad(message: &str) -> (u16, String) {
    (400, json!({"error": message}).to_string())
}

fn not_found(message: &str) -> (u16, String) {
    (404, json!({"error": message}).to_string())
}

/// Status shown in the board is derived only from persisted check rows. A
/// missing check stays `not_run`, never `passed`.
pub fn check_display(outcome: Option<CheckOutcome>) -> &'static str {
    match outcome {
        Some(CheckOutcome::Passed) => "passed",
        Some(CheckOutcome::Failed) => "failed",
        Some(CheckOutcome::NotRun) | None => "not_run",
    }
}

/// Helper used by tests that need a Response body without a socket.
pub fn body_bytes(text: &str) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    use std::io::Write;
    let _ = cursor.write_all(text.as_bytes());
    cursor.into_inner()
}

/// Method names accepted by the API, for client code generation.
pub const METHODS: &[&str] = &["GET", "POST"];

/// Keep tiny_http's Method type referenced so API users can build requests.
pub fn method_from(name: &str) -> Method {
    match name {
        "POST" => Method::Post,
        _ => Method::Get,
    }
}
