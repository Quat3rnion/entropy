use super::*;

impl Api {
    pub(super) fn handle_sessions(
        &self,
        operation: crate::server::routes::Sessions,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Sessions::*;
        let routes::Call {
            method,
            parts,
            path,
            body,
            token,
            ..
        } = *call;
        match operation {
            PostSessionsIdUndo => {
                let id = &parts[2];
                let action = &parts[3];
                let force = match checkpoint_force(body) {
                    Ok(force) => force,
                    Err(err) => return bad(&err),
                };
                match self.controller.rewind_session(id, *action == "redo", force) {
                    Ok(report) => ok(json!(report)),
                    Err(err) => bad(&err),
                }
            }
            PutSessionsIdProfile => {
                let id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or_default();
                let Some(profile) = payload["profile_id"].as_str() else {
                    return bad("Select a profile.");
                };
                match self.controller.switch_chat_profile(id, profile) {
                    Ok(session) => ok(json!(session)),
                    Err(err) => bad(&err),
                }
            }
            GetSessionsIdSpending => {
                let id = &parts[2];
                let project = match self.controller.sessions.get(id) {
                    Ok(Some(session)) => session.project,
                    Ok(None) => return not_found("session not found"),
                    Err(err) => return bad(&err.to_string()),
                };
                crate::spending::session_view(&self.controller, &project, id)
                    .map_or_else(|err| bad(&err), ok)
            }
            PostSessions => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let agent = payload["agent"].as_str().unwrap_or("worker");
                let project = payload["project"].as_str().unwrap_or("");
                let goal = payload["goal"].as_str().unwrap_or("");
                let created = if let Some(id) = payload["profile_id"].as_str() {
                    self.controller
                        .active_profile(project, id)
                        .and_then(|profile| {
                            let agent = self.controller.profile_agent(&profile)?;
                            self.controller
                                .sessions
                                .create_profile(&agent.name, project, goal, id)
                                .map_err(|e| e.to_string())
                        })
                } else {
                    self.controller
                        .sessions
                        .create(agent, project, goal)
                        .map_err(|e| e.to_string())
                };
                match created {
                    Ok(session) => (201, serde_json::to_string(&session).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetSessions => {
                let project = query_param(path, "project");
                match self.controller.sessions.list(project.as_deref()) {
                    Ok(sessions) => ok(json!(sessions)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetSessionsSearch => {
                let project = query_param(path, "project").unwrap_or_default();
                let needle = query_param_text(path, "q")
                    .or_else(|| query_param_text(path, "needle"))
                    .unwrap_or_default();
                // The wildcard match is unchanged; a limit pages the same order
                // with an exclusive updated_at|id continuation.
                let limit = match query_param(path, "limit") {
                    None => None,
                    Some(raw) => match raw.parse::<usize>() {
                        Ok(n) if (1..=1000).contains(&n) => Some(n),
                        _ => return bad("The limit must be a whole number from 1 to 1000."),
                    },
                };
                let before = match query_param(path, "cursor") {
                    None => None,
                    Some(raw) => match crate::sessions::SessionSearchCursor::parse(&raw) {
                        Some(cursor) => Some(cursor),
                        None => return bad("The cursor must be a session's updated_at|id pair."),
                    },
                };
                if before.is_some() && limit.is_none() {
                    return bad("A cursor needs a limit.");
                }
                match self.controller.sessions.search_page(
                    &project,
                    &needle,
                    limit.map(|limit| crate::sessions::SessionSearchPage { limit, before }),
                ) {
                    Ok(sessions) => ok(json!(sessions)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetSessionsSession => {
                let session_id = &parts[2];
                match self.controller.sessions.get(session_id) {
                    Ok(Some(session)) => match self.controller.sessions.compactions(session_id) {
                        Ok(entries) => {
                            let mut detail = json!(session);
                            detail["compactions"] =
                                json!({"total": entries.len(), "entries": entries});
                            ok(detail)
                        }
                        Err(err) => bad(&err.to_string()),
                    },
                    Ok(None) => not_found(session_id),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetSessionsSessionTranscript => {
                let session_id = &parts[2];
                match self.controller.sessions.transcript(session_id) {
                    Ok(mut entries) => {
                        self.transcript_approval_states(session_id, &mut entries);
                        ok(json!(entries))
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetSessionsSessionApprovalReview => {
                match self.approval_principal_role(token) {
                    Ok(None) => {
                        return (
                            401,
                            json!({"error":"Sign in to view the approval."}).to_string(),
                        )
                    }
                    Ok(Some(role)) if role >= crate::auth::Role::Operator => {}
                    Ok(Some(_)) => {
                        return (
                            403,
                            json!({"error":"An Operator role is required."}).to_string(),
                        )
                    }
                    Err(refusal) => return refusal,
                }
                let session = &parts[2];
                let id = &parts[4];
                let entries = match self.controller.sessions.recorded_transcript(session) {
                    Ok(entries) => entries,
                    Err(err) => return bad(&err.to_string()),
                };
                let found = entries.iter().find_map(|entry| {
                    let info = Self::transcript_approval(entry)?;
                    (info["request_id"].as_str() == Some(id)).then_some(info)
                });
                let Some(info) = found else {
                    return not_found("No approval for this transcript.");
                };
                match self
                    .controller
                    .permissions
                    .transcript_review(Self::approval_session(&info, session), id)
                {
                    Ok(Some(review)) => ok(json!(review)),
                    Ok(None) => not_found("No decided proposal for this approval."),
                    Err(err) => bad(&err),
                }
            }
            PostSessionsSessionInject => {
                let session_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let kind = match payload["kind"].as_str().unwrap_or("steer") {
                    "stop" => crate::sessions::InjectionKind::Stop,
                    "queue" => crate::sessions::InjectionKind::Queue,
                    "steer" => crate::sessions::InjectionKind::Steer,
                    _ => return bad("kind must be steer, queue or stop"),
                };
                let text = payload["text"].as_str().unwrap_or("").trim();
                if kind != crate::sessions::InjectionKind::Stop && text.is_empty() {
                    return bad("a message is required");
                }
                match self.controller.sessions.inject(session_id, kind, text) {
                    Ok(mut injection) if kind == crate::sessions::InjectionKind::Stop => match self
                        .controller
                        .sessions
                        .stop_with_injection(session_id, None, Some(&injection))
                    {
                        Ok(report) => {
                            injection.state = crate::sessions::InjectionState::Delivered;
                            injection.delivered_at = Some(chrono::Utc::now());
                            let mut body = match serde_json::to_value(&injection) {
                                Ok(value) => value,
                                Err(err) => return bad(&err.to_string()),
                            };
                            if let Some(error) = report.cleanup_error {
                                body["cleanup"] = json!({"state": "failed", "error": error});
                            }
                            (201, body.to_string())
                        }
                        Err(err) => bad(&err.to_string()),
                    },
                    Ok(injection) => (201, serde_json::to_string(&injection).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PatchSessionsSessionInjectionsId => {
                let session_id = &parts[2];
                let id = &parts[4];
                let (mut text, mut before) = (None, None);
                let payload;
                if method == "PATCH" {
                    payload = match serde_json::from_str::<Value>(body) {
                        Ok(value) => value,
                        Err(err) => return bad(&err.to_string()),
                    };
                    if let Some(value) = payload.get("text") {
                        text = match value
                            .as_str()
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                        {
                            Some(value) => Some(value),
                            None => return bad("a message is required"),
                        };
                    }
                    if let Some(value) = payload.get("before_id") {
                        before = if value.is_null() {
                            Some(None)
                        } else if let Some(value) = value.as_str() {
                            Some(Some(value))
                        } else {
                            return bad("before_id must be an injection ID or null");
                        };
                    }
                    if text.is_none() && before.is_none() {
                        return bad("text or before_id is required");
                    }
                }
                match self.controller.sessions.update_queue(
                    session_id,
                    id,
                    text,
                    before,
                    method == "DELETE",
                ) {
                    Ok(()) => ok(json!({"id":id})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostSessionsSessionStop => {
                let session_id = &parts[2];
                let project = if body.trim().is_empty() {
                    None
                } else {
                    match serde_json::from_str::<Value>(body) {
                        Ok(value) if value.get("project_id").is_none() => None,
                        Ok(value) => match value["project_id"].as_str().filter(|id| !id.is_empty())
                        {
                            Some(id) => Some(id.to_string()),
                            None => return bad("project_id must be a non-empty string"),
                        },
                        Err(err) => return bad(&err.to_string()),
                    }
                };
                match self
                    .controller
                    .sessions
                    .stop(session_id, project.as_deref())
                {
                    Ok(report) => ok(json!({
                        "session_id": session_id,
                        "status": "stopped",
                        "cleanup": match report.cleanup_error {
                            Some(error) => json!({"state": "failed", "error": error}),
                            None => json!({"state": "clean"}),
                        },
                    })),
                    Err(crate::sessions::SessionError::NotFound(_)) => not_found(session_id),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetSessionsSessionInjections => {
                let session_id = &parts[2];
                match self.controller.sessions.injections(session_id) {
                    Ok(injections) => ok(json!(injections)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostSessionsSessionReconcile => {
                let session_id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                // An unrecognized status is refused, not silently completed:
                // reconciliation is an explicit operator decision.
                let status = match payload["status"].as_str() {
                    Some("failed") => crate::sessions::SessionStatus::Failed,
                    Some("stopped") => crate::sessions::SessionStatus::Stopped,
                    Some("completed") => crate::sessions::SessionStatus::Completed,
                    _ => return bad("reconciliation must be completed, failed or stopped"),
                };
                match self.controller.sessions.reconcile(session_id, status) {
                    Ok(cleanup_error) => {
                        let mut body =
                            json!({"session_id": session_id, "status": format!("{status:?}")});
                        if status == crate::sessions::SessionStatus::Stopped {
                            body["cleanup"] = match cleanup_error {
                                Some(error) => json!({"state": "failed", "error": error}),
                                None => json!({"state": "clean"}),
                            };
                        }
                        ok(body)
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
        }
    }
}
