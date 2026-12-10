use super::*;

impl Api {
    pub(super) fn handle_knowledge(
        &self,
        operation: crate::server::routes::Knowledge,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Knowledge::*;
        let routes::Call {
            parts,
            path,
            body,
            token,
            ..
        } = *call;
        match operation {
            GetKnowledgeNotes => {
                let project = query_param(path, "project").unwrap_or_default();
                match self.controller.knowledge.notes(&project) {
                    Ok(notes) => ok(json!(notes)),
                    Err(err) => bad(&err),
                }
            }
            PostKnowledgeNotes => {
                let note: crate::knowledge::Note = match serde_json::from_str(body) {
                    Ok(note) => note,
                    Err(err) => return bad(&err.to_string()),
                };
                let expected = query_param(path, "expected").unwrap_or_default();
                let expected = if expected.is_empty() {
                    None
                } else {
                    Some(expected.as_str())
                };
                match self.controller.knowledge.upsert_note(&note, expected) {
                    Ok(saved) => ok(json!(saved)),
                    Err(err) => bad(&err),
                }
            }
            GetKnowledgeTodos => {
                let project = query_param(path, "project").unwrap_or_default();
                let plan = query_param(path, "plan");
                match self.controller.knowledge.todos(&project, plan.as_deref()) {
                    Ok(todos) => ok(json!(todos)),
                    Err(err) => bad(&err),
                }
            }
            PostKnowledgeTodos => {
                let todo: crate::knowledge::Todo = match serde_json::from_str(body) {
                    Ok(todo) => todo,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.knowledge.upsert_todo(&todo) {
                    Ok(saved) => ok(json!(saved)),
                    Err(err) => bad(&err),
                }
            }
            GetKnowledgePlans => {
                let project = query_param(path, "project").unwrap_or_default();
                match self.controller.knowledge.plans(&project) {
                    Ok(plans) => ok(json!(plans)),
                    Err(err) => bad(&err),
                }
            }
            PostKnowledgePlans => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let project = payload["project_id"].as_str().unwrap_or("");
                let title = payload["title"].as_str().unwrap_or("");
                let markdown = payload["markdown"].as_str().unwrap_or("");
                match self
                    .controller
                    .knowledge
                    .create_plan(project, title, markdown)
                {
                    Ok(plan) => (201, serde_json::to_string(&plan).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            PostKnowledgePlansPlanIdReview => {
                use crate::knowledge::PlanStatus;

                let plan_id = &parts[3];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let status = match payload["status"].as_str().unwrap_or("proposed") {
                    "changes_requested" => PlanStatus::ChangesRequested,
                    "approved" => PlanStatus::Approved,
                    "in_progress" => PlanStatus::InProgress,
                    "verified" => PlanStatus::Verified,
                    _ => PlanStatus::Proposed,
                };
                // Only decisions have a reviewer. Ignore any client-supplied name.
                let reviewer = match status {
                    PlanStatus::ChangesRequested | PlanStatus::Approved => {
                        if self.auth_required() {
                            match token
                                .map(|token| self.controller.auth.session(token))
                                .transpose()
                            {
                                Ok(Some(Some(principal))) => Some(principal.name),
                                Ok(_) => {
                                    return (401, json!({"error":"sign in required"}).to_string())
                                }
                                Err(err) => return (500, json!({"error":err}).to_string()),
                            }
                        } else {
                            Some("operator".into())
                        }
                    }
                    _ => None,
                };
                let revision = payload["revision"].as_str();
                let rationale = payload["rationale"].as_str();
                match self.controller.knowledge.set_plan_status(
                    plan_id,
                    status,
                    reviewer.as_deref(),
                    revision,
                    rationale,
                ) {
                    Ok(plan) => ok(json!(plan)),
                    Err(err) => bad(&err),
                }
            }
            PostKnowledgePlansPlanIdEdit => {
                let plan_id = &parts[3];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let markdown = payload["markdown"].as_str().unwrap_or("");
                let expected = payload["revision"].as_str().unwrap_or("");
                match self
                    .controller
                    .knowledge
                    .set_plan_markdown(plan_id, markdown, expected)
                {
                    Ok(plan) => ok(json!(plan)),
                    Err(err) => bad(&err),
                }
            }
            GetKnowledgeArtifacts => {
                let project = query_param(path, "project").unwrap_or_default();
                let owner_kind = query_param(path, "kind").unwrap_or_default();
                let owner_id = query_param(path, "owner").unwrap_or_default();
                match self
                    .controller
                    .knowledge
                    .artifacts(&project, &owner_kind, &owner_id)
                {
                    Ok(artifacts) => ok(json!(artifacts)),
                    Err(err) => bad(&err),
                }
            }
            PostKnowledgeArtifacts => {
                let artifact: crate::knowledge::Artifact = match serde_json::from_str(body) {
                    Ok(artifact) => artifact,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.knowledge.upsert_artifact(&artifact) {
                    Ok(saved) => ok(json!(saved)),
                    Err(err) => bad(&err),
                }
            }
            PostKnowledgePin => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let session = payload["session_id"].as_str().unwrap_or("");
                let kind = payload["kind"].as_str().unwrap_or("");
                let id = payload["id"].as_str().unwrap_or("");
                match self.controller.knowledge.pin(session, kind, id) {
                    Ok(()) => ok(json!({"session_id": session, "kind": kind, "id": id})),
                    Err(err) => bad(&err),
                }
            }
            GetKnowledgePinned => {
                let session = query_param(path, "session").unwrap_or_default();
                match self.controller.knowledge.pinned(&session) {
                    Ok(pinned) => ok(json!(pinned)),
                    Err(err) => bad(&err),
                }
            }
            GetKnowledgeSearch => {
                let project = query_param(path, "project").unwrap_or_default();
                let needle = query_param(path, "q").unwrap_or_default();
                match self.controller.knowledge.search(&project, &needle) {
                    Ok(found) => ok(found),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}
