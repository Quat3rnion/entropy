//! Ultra-plan mode (card t_91ba88ec): plan-artifact HTTP surface. Mutating
//! routes are Operator-gated; a review decision always takes its reviewer from
//! the authenticated principal, never from the request body, so an agent can
//! never self-approve.

use super::*;
use crate::board::plans::ReviewChange;
use crate::board::BoardError;
use crate::server::routes::Plans;

impl Api {
    pub(super) fn handle_plans(
        &self,
        operation: Plans,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use Plans::*;
        let routes::Call {
            parts, body, token, ..
        } = *call;
        let payload = || -> Result<Value, (u16, String)> {
            if body.trim().is_empty() {
                Ok(json!({}))
            } else {
                serde_json::from_str(body).map_err(|err| bad(&err.to_string()))
            }
        };
        let stored = |result: Result<crate::board::plans::PlanArtifact, BoardError>| match result {
            Ok(plan) => ok(json!(plan)),
            Err(BoardError::NotFound(err)) => not_found(&err),
            Err(BoardError::PlanConflict(err)) => (409, json!({"error": err}).to_string()),
            Err(err) => bad(&err.to_string()),
        };
        match operation {
            GetProjectsProjectPlans => {
                let project = parts[2];
                match self.controller.board.plan_artifacts(project) {
                    Ok(plans) => ok(json!(plans)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostProjectsProjectPlans => {
                let project = parts[2];
                let payload = match payload() {
                    Ok(payload) => payload,
                    Err(response) => return response,
                };
                let title = payload["title"].as_str().unwrap_or("");
                let source_prompt = payload["source_prompt"].as_str().unwrap_or("");
                let ceiling = match payload.get("cost_ceiling_usd") {
                    None | Some(Value::Null) => None,
                    Some(value) => match value.as_f64() {
                        Some(ceiling) => Some(ceiling),
                        None => return bad("cost_ceiling_usd must be a number or null."),
                    },
                };
                match self.controller.board.create_plan_artifact(
                    project,
                    title,
                    source_prompt,
                    ceiling,
                ) {
                    Ok(plan) => (201, serde_json::to_string(&plan).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetPlansId => {
                let id = parts[2];
                match self.controller.board.plan_artifact(id) {
                    Ok(Some(plan)) => ok(json!(plan)),
                    Ok(None) => not_found("plan not found"),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostPlansIdDraft => {
                let id = parts[2];
                let payload = match payload() {
                    Ok(payload) => payload,
                    Err(response) => return response,
                };
                // The draft request carries the per-launch choices: extra
                // roles, the swarm size cap and the run's cost ceiling.
                let request = match crate::plans::DraftRequest::from_payload(&payload) {
                    Ok(request) => request,
                    Err(err) => return bad(&err),
                };
                match crate::plans::draft(&self.controller, id, &request) {
                    Ok(plan) => ok(json!(plan)),
                    Err(crate::plans::DraftError::NotFound(message)) => not_found(&message),
                    Err(crate::plans::DraftError::Invalid(message)) => bad(&message),
                    Err(err) => (409, json!({"error": err.message()}).to_string()),
                }
            }
            PostPlansIdEdit => {
                let id = parts[2];
                let payload = match payload() {
                    Ok(payload) => payload,
                    Err(response) => return response,
                };
                let markdown = payload["markdown"].as_str().unwrap_or("");
                let revision = payload["revision"].as_str().unwrap_or("");
                stored(
                    self.controller
                        .board
                        .edit_plan_markdown(id, markdown, revision),
                )
            }
            PostPlansIdReview => {
                let id = parts[2];
                let payload = match payload() {
                    Ok(payload) => payload,
                    Err(response) => return response,
                };
                let revision = payload["revision"].as_str().unwrap_or("");
                let comment = payload["comment"].as_str();
                let change = match payload["action"].as_str().unwrap_or("") {
                    "approve" => ReviewChange::Approve(comment.map(str::to_owned)),
                    "reject" => ReviewChange::Reject(comment.unwrap_or("").to_owned()),
                    "request_revision" => {
                        ReviewChange::RequestRevision(comment.unwrap_or("").to_owned())
                    }
                    _ => return bad("action must be approve, reject, or request_revision."),
                };
                // The reviewer is the authenticated principal. A name in the
                // body is never trusted.
                let reviewer = if self.auth_required() {
                    match token
                        .map(|token| self.controller.auth.session(token))
                        .transpose()
                    {
                        Ok(Some(Some(principal))) => principal.name,
                        Ok(_) => return (401, json!({"error": "sign in required"}).to_string()),
                        Err(err) => return (500, json!({"error": err}).to_string()),
                    }
                } else {
                    "operator".to_owned()
                };
                stored(
                    self.controller
                        .board
                        .review_plan_artifact(id, revision, change, &reviewer),
                )
            }
            GetPlansIdCardGraph => {
                let id = parts[2];
                // The preview and the writer share one function, so the
                // previewed graph is exactly what generation writes.
                match self.controller.board.plan_card_graph(id) {
                    Ok(graph) => ok(json!(graph)),
                    Err(BoardError::NotFound(err)) => not_found(&err),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostPlansIdGenerate => {
                let id = parts[2];
                let payload = match payload() {
                    Ok(payload) => payload,
                    Err(response) => return response,
                };
                // Generation is bound to the revision the operator reviewed,
                // like the edit path: a missing or stale revision is refused.
                let revision = payload["revision"].as_str().unwrap_or("");
                if revision.is_empty() {
                    return bad("revision is required: the revision the operator reviewed.");
                }
                stored(self.controller.board.generate_plan_cards(id, revision))
            }
        }
    }
}
