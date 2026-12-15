use super::*;

impl Api {
    pub(super) fn handle_cards(
        &self,
        operation: crate::server::routes::Cards,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Cards::*;
        let routes::Call {
            method,
            parts,
            path,
            body,
            ..
        } = *call;
        match operation {
            GetCardsCardRecipe => {
                let card = &parts[2];
                let card = match self.controller.board.card(card) {
                    Ok(card) if card.recipe.is_some() => card,
                    _ => return not_found("This card is not a recipe run."),
                };
                crate::recipes::progress(&self.controller, &card).map_or_else(|err| bad(&err), ok)
            }
            GetCardsCardEnvironment => {
                let card = &parts[2];
                let card = match self.controller.board.card(card) {
                    Ok(card) => card,
                    Err(err) => return not_found(&err.to_string()),
                };
                self.environment_selection(method, &card.project_id, &card.id, body)
            }
            GetCardsCardBuildLogs => {
                let board = &self.controller.board;
                match (
                    query_param_text(path, "attempt"),
                    query_param_text(path, "phase"),
                ) {
                    (None, None) => match board.build_log_previews(&parts[2]) {
                        Ok(rows) => ok(Value::Array(rows)),
                        Err(err) => bad(&err.to_string()),
                    },
                    (Some(attempt), Some(phase)) => {
                        match board.build_log(&parts[2], &attempt, &phase) {
                            Ok(Some(output)) => ok(json!({"output":output})),
                            Ok(None) => not_found("No build log for this attempt and phase."),
                            Err(err) => bad(&err.to_string()),
                        }
                    }
                    _ => bad("Specify both attempt and phase for full output."),
                }
            }
            // Latest run transcript: {session, entries, runs}, or null when the
            // card never ran with a recorded session.
            GetCardsCardTranscript => {
                let card_id = &parts[2];
                let sessions = &self.controller.sessions;
                let runs = match sessions.card_sessions(card_id) {
                    Ok(runs) => runs,
                    Err(err) => return bad(&err.to_string()),
                };
                let chosen = query_param(path, "session")
                    .filter(|id| runs.contains(id))
                    .or_else(|| runs.first().cloned());
                match chosen {
                    None => ok(Value::Null),
                    Some(id) => match (sessions.get(&id), sessions.transcript(&id)) {
                        (Ok(session), Ok(mut entries)) => {
                            self.transcript_approval_states(&id, &mut entries);
                            ok(json!({"session": session, "entries": entries, "runs": runs}))
                        }
                        (Err(err), _) | (_, Err(err)) => bad(&err.to_string()),
                    },
                }
            }
            PostCardsCardRelease => {
                let card_id = &parts[2];
                match self.controller.release_card(card_id) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => bad(&err),
                }
            }
            PostCardsCardAutoRun => {
                let card_id = &parts[2];
                // Bounded automatic run: the controller reserves, runs the
                // agent loop, verifies and lands the card; the circuit
                // breaker blocks it after repeated failures. An optional
                // `acp` target routes the run through a registered external
                // agent instead of the hosted model loop.
                let payload = if body.trim().is_empty() {
                    json!({})
                } else {
                    match serde_json::from_str::<Value>(body) {
                        Ok(value) if value.is_object() => value,
                        _ => return bad("Expected a JSON object for the card run."),
                    }
                };
                let max_attempts = payload["max_attempts"].as_u64().unwrap_or(3).min(10) as u32;
                let acp: Option<crate::acp_client::card::AcpCardTarget> = match payload.get("acp") {
                    None => None,
                    Some(value) => {
                        // An external process requires the same signed-in operator
                        // as a direct ACP prompt, even on an otherwise open panel.
                        if let Err(response) =
                            self.authorize("POST", "/api/projects/{project}/acp/prompt", call.token)
                        {
                            return response;
                        }
                        match serde_json::from_value(value.clone()) {
                            Ok(target) => Some(target),
                            Err(err) => return bad(&err.to_string()),
                        }
                    }
                };
                match self
                    .controller
                    .auto_run_card_with(card_id, max_attempts, acp)
                {
                    Ok(outcome) => ok(serde_json::to_value(outcome).unwrap_or(json!({}))),
                    Err(err) => bad(&err),
                }
            }
            PatchCardsCardPlan => {
                let card = &parts[2];
                self.change_card_plan(card, "edit", body)
            }
            PostCardsCardPlanApprove => {
                let card = &parts[2];
                let action = &parts[4];
                self.change_card_plan(card, action, body)
            }
            PostCardsCardSchedule => {
                let card_id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let kind = if payload["kind"]["type"].as_str() == Some("daily") {
                    crate::scheduler::ScheduleKind::Daily {
                        time: payload["kind"]["time"].as_str().unwrap_or("").to_string(),
                    }
                } else {
                    crate::scheduler::ScheduleKind::Interval {
                        seconds: payload["kind"]["seconds"].as_u64().unwrap_or(86400),
                    }
                };
                let created = self.controller.agents.with_definition_bindings(|| {
                    let card = self
                        .controller
                        .board
                        .card(card_id)
                        .map_err(|err| err.to_string())?;
                    if payload["project_id"]
                        .as_str()
                        .is_some_and(|id| id != card.project_id)
                    {
                        return Err("The scheduled card belongs to another project.".into());
                    }
                    self.controller
                        .active_profile(&card.project_id, &card.owner_profile)?;
                    self.controller.schedules.create_for_profile(
                        &crate::scheduler::ScheduleTarget::Card {
                            id: (*card_id).into(),
                        },
                        &card.project_id,
                        kind,
                        chrono::Utc::now(),
                        &card.owner_profile,
                    )
                });
                match created {
                    Ok(schedule) => (201, serde_json::to_string(&schedule).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            GetCardsCardWorktree => {
                let card_id = &parts[2];
                match self.controller.card_worktree(card_id) {
                    Ok(record) => ok(record),
                    Err(err) => bad(&err),
                }
            }
            DeleteCardsCardWorktree => {
                let card_id = &parts[2];
                let force = query_param(path, "force").as_deref() == Some("1");
                match self.controller.card_worktree_remove(card_id, force) {
                    Ok(()) => ok(json!({"card_id": card_id, "removed": true})),
                    Err(err) => bad(&err),
                }
            }
            PostCardsCardMove => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let Ok(status) = serde_json::from_value(payload["status"].clone()) else {
                    return bad("Select a valid destination status.");
                };
                match self
                    .controller
                    .board
                    .move_card_status(card_id, status)
                    .and_then(|card| self.controller.end_moved_card(card))
                {
                    Ok(card) => {
                        if status == crate::board::CardStatus::Archived {
                            if let Err(error) = self.controller.queue.remove_target("card", card_id)
                            {
                                return bad(&error);
                            }
                        }
                        if matches!(
                            status,
                            crate::board::CardStatus::Paused
                                | crate::board::CardStatus::Canceled
                                | crate::board::CardStatus::Blocked
                        ) {
                            if let Err(error) = self.controller.stop_card_sessions(card_id) {
                                return bad(&error);
                            }
                        }
                        ok(self.card_payload(&card))
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetCardsCard => {
                let card_id = &parts[2];
                // Polling must not write an inspect event on every refresh.
                match self.controller.board.card(card_id) {
                    Ok(card) => ok(self.card_with_forge_wait(&card)),
                    Err(err) => not_found(&err.to_string()),
                }
            }
            PutCardsCardProfile => {
                let card_id = &parts[2];
                let payload: Value = serde_json::from_str(body).unwrap_or_default();
                let result = (|| -> Result<_, String> {
                    let card = self
                        .controller
                        .board
                        .card(card_id)
                        .map_err(|err| err.to_string())?;
                    let id = payload["profile_id"]
                        .as_str()
                        .ok_or("Select an owner profile.")?;
                    self.controller.active_profile(&card.project_id, id)?;
                    self.controller
                        .board
                        .set_owner_profile(card_id, id)
                        .map_err(|err| err.to_string())
                })();
                match result {
                    Ok(card) => ok(self.card_with_forge_wait(&card)),
                    Err(err) => bad(&err),
                }
            }
            GetCardsCardPublish => {
                let card_id = &parts[2];
                match self.controller.board.publication(card_id) {
                    Ok(row) => ok(row.map_or(Value::Null, |row| row.summary())),
                    Err(err) => not_found(&err.to_string()),
                }
            }
            PostCardsCardPublishRetry => {
                let card_id = &parts[2];
                let action = &parts[4];
                if serde_json::from_str::<Value>(body)
                    .ok()
                    .and_then(|v| v["confirm"].as_bool())
                    != Some(true)
                {
                    return bad("Confirm the publication action first.");
                }
                let Ok(_guard) = self.controller.publish_gate.try_lock() else {
                    return (409, json!({"error": "Publication is in progress. Try again after the current step."}).to_string());
                };
                match self
                    .controller
                    .board
                    .publication_action(card_id, *action == "retry")
                {
                    Ok(row) => ok(row.summary()),
                    Err(crate::board::BoardError::NotFound(err)) => not_found(&err),
                    Err(err) => (409, json!({"error": err.to_string()}).to_string()),
                }
            }
            PostCardsCardInspect => {
                let card_id = &parts[2];
                match self.controller.board.inspect(card_id) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => not_found(&err.to_string()),
                }
            }
            GetCardsCardEvents => {
                let card_id = &parts[2];
                match self.controller.board.events(card_id) {
                    Ok(events) => ok(json!(events)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetCardsCardAttempts => {
                let card_id = &parts[2];
                match self.controller.board.attempts(card_id) {
                    Ok(attempts) => ok(json!(attempts)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetCardsCardWorkspace => {
                let card_id = &parts[2];
                ok(json!({
                    "card_id": card_id,
                    "file_owner": Value::Null,
                    "mode": "shared_tree"
                }))
            }
            GetCardsCardChildren => {
                let card_id = &parts[2];
                match self.controller.board.assigned_children(card_id) {
                    Ok(rows) => ok(json!(rows.iter().map(|row| row.view()).collect::<Vec<_>>())),
                    Err(crate::board::BoardError::NotFound(_)) => not_found("card not found"),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardChildren => {
                let card_id = &parts[2];
                let request = match serde_json::from_str(body) {
                    Ok(request) => request,
                    Err(err) => return bad(&err.to_string()),
                };
                match crate::delegation::split(&self.controller, card_id, None, None, None, request)
                {
                    Ok(rows) => (201, json!(rows).to_string()),
                    Err(err) => bad(&err),
                }
            }
            GetCardsCardBudget => {
                let card_id = &parts[2];
                match self.controller.budgets.status(card_id) {
                    Ok(status) => ok(json!({"card_id": card_id, "status": format!("{status:?}")})),
                    Err(_) => ok(json!({"card_id": card_id, "status": "unavailable"})),
                }
            }
            GetCardsIdSpending => {
                let id = &parts[2];
                let card = match self.controller.board.card(id) {
                    Ok(card) => card,
                    Err(err) => return not_found(&err.to_string()),
                };
                let result = if method == "PUT" {
                    serde_json::from_str(body)
                        .map_err(|e| e.to_string())
                        .and_then(|limits| {
                            crate::spending::save_card(&self.controller, &card, &limits)
                        })
                } else {
                    crate::spending::card_view(&self.controller, &card)
                };
                result.map_or_else(|err| bad(&err), ok)
            }
            PostCardsIdSpendingResume => {
                let id = &parts[2];
                match self.controller.board.resume_spending(id, true) {
                    Ok(true) => ok(json!({"resumed":true})),
                    Ok(false) => bad("This card is not paused by a spending limit."),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetCardsCardPatch => {
                let card_id = &parts[2];
                match self.controller.journal.recover(card_id) {
                    Ok(state) => ok(json!(state.patch)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsTriage => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let project = payload["project_id"].as_str().unwrap_or("");
                let title = payload["title"].as_str().unwrap_or("");
                let body_text = payload["body"].as_str().unwrap_or("");
                let priority = payload["priority"].as_i64().unwrap_or(0) as i32;
                match self
                    .controller
                    .board
                    .create_triage_card(project, title, body_text, priority)
                {
                    Ok(card) => (201, self.card_payload(&card).to_string()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardSpecify => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.board.specify_card(
                    card_id,
                    payload["goal"].as_str().unwrap_or(""),
                    payload["approach"].as_str().unwrap_or(""),
                    payload["acceptance"].as_str().unwrap_or(""),
                ) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardBlock => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let kind = match payload["kind"].as_str().unwrap_or("needs_input") {
                    "dependency" => crate::board::BlockKind::Dependency,
                    "capability" => crate::board::BlockKind::Capability,
                    "transient" => crate::board::BlockKind::Transient,
                    _ => crate::board::BlockKind::NeedsInput,
                };
                match self.controller.block_card(
                    card_id,
                    kind,
                    payload["reason"].as_str().unwrap_or(""),
                ) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardUnblock => {
                let card_id = &parts[2];
                match self.controller.board.unblock_card(card_id) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardChanges => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.board.request_changes(
                    card_id,
                    payload["reviewer"].as_str().unwrap_or(""),
                    payload["rationale"].as_str().unwrap_or(""),
                ) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardReopenReview => {
                let card_id = &parts[2];
                match self.controller.board.reopen_review(card_id) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardArchive => {
                let card_id = &parts[2];
                match self.controller.archive_card(card_id) {
                    Ok(card) => {
                        if let Err(err) = self.controller.queue.remove_target("card", card_id) {
                            return bad(&err);
                        }
                        ok(self.card_payload(&card))
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardComplete => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let metadata = payload["metadata"].to_string();
                match self.controller.board.complete_card(
                    card_id,
                    payload["summary"].as_str().unwrap_or(""),
                    &metadata,
                ) {
                    Ok(card) => ok(self.card_payload(&card)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardContract => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let checks: Vec<&str> = payload["checks"]
                    .as_array()
                    .map(|values| values.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                match self
                    .controller
                    .board
                    .set_completion_contract(card_id, &checks)
                {
                    Ok(()) => ok(json!({"card_id": card_id, "checks": checks})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardLink => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self
                    .controller
                    .board
                    .link(card_id, payload["child_id"].as_str().unwrap_or(""))
                {
                    Ok(()) => ok(json!({"parent": card_id})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardUnlink => {
                let card_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                match self
                    .controller
                    .board
                    .unlink(card_id, payload["child_id"].as_str().unwrap_or(""))
                {
                    Ok(()) => ok(json!({"parent": card_id})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetCardsCardExecution => {
                let card_id = &parts[2];
                match self.controller.overrides.get(card_id) {
                    Ok(Some(override_)) => ok(execution_payload(&override_)),
                    Ok(None) => {
                        ok(json!({"card_id": card_id, "revision": 0, "unlimited_run_budget": null}))
                    }
                    Err(err) => bad(&err.to_string()),
                }
            }
            PutCardsCardExecution => {
                let card_id = &parts[2];
                let mut payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let previous = match self.controller.overrides.get(card_id) {
                    Ok(row) => row,
                    Err(err) => return bad(&err.to_string()),
                };
                let expected = payload["revision"].as_u64().unwrap_or(0);
                let unlimited_run_budget = match payload.get("unlimited_run_budget") {
                    None => previous.as_ref().and_then(|row| row.unlimited_run_budget),
                    Some(value) => match serde_json::from_value::<Option<bool>>(value.clone()) {
                        Ok(mode) => mode,
                        Err(_) => return bad("unlimited_run_budget must be true, false or null"),
                    },
                };
                let target = |key: &str, saved| match payload.get(key) {
                    Some(value) => serde_json::from_value::<
                        Option<crate::model_routing::PhaseTarget>,
                    >(value.clone()),
                    None => Ok(saved),
                };
                let planner_model = match target(
                    "planner_model",
                    previous.as_ref().and_then(|row| row.planner_model.clone()),
                ) {
                    Ok(model) => model,
                    Err(err) => return bad(&err.to_string()),
                };
                let editor_model = match target(
                    "editor_model",
                    previous.as_ref().and_then(|row| row.editor_model.clone()),
                ) {
                    Ok(model) => model,
                    Err(err) => return bad(&err.to_string()),
                };
                if payload.get("planner_model").is_some() || payload.get("editor_model").is_some() {
                    let card = match self.controller.board.card(card_id) {
                        Ok(card) => card,
                        Err(err) => return bad(&err.to_string()),
                    };
                    if let Err(err) = self.controller.validate_phase_targets(
                        Some(&card.project_id),
                        payload
                            .get("planner_model")
                            .and(planner_model.as_ref())
                            .into_iter()
                            .chain(payload.get("editor_model").and(editor_model.as_ref())),
                    ) {
                        return bad(&err);
                    }
                }
                // Changing the budget mode alone must not replace other overrides.
                if payload.get("unlimited_run_budget").is_some() {
                    if let (Some(row), Some(fields)) = (&previous, payload.as_object_mut()) {
                        if let Value::Object(mut saved) = json!(row) {
                            saved.append(fields);
                            *fields = saved;
                        }
                    }
                }
                let plan_mode =
                    match serde_json::from_value::<Option<bool>>(payload["plan_mode"].clone()) {
                        Ok(mode) => mode,
                        Err(_) => return bad("plan_mode must be true, false or null"),
                    };
                let override_ = crate::overrides::ExecutionOverride {
                    card_id: card_id.to_string(),
                    model: payload["model"].as_str().map(str::to_string),
                    provider: payload["provider"].as_str().map(str::to_string),
                    skills: payload["skills"]
                        .as_array()
                        .map(|values| {
                            values
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                    tool_allow: payload["tool_allow"].as_array().map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    }),
                    credential_scope: payload["credential_scope"].as_str().map(str::to_string),
                    worktree: payload["worktree"].as_bool().unwrap_or(false),
                    auto_run: payload["auto_run"].as_bool().unwrap_or(false),
                    plan_mode,
                    planner_model,
                    editor_model,
                    auto_max_attempts: payload["auto_max_attempts"].as_u64().unwrap_or(3) as u32,
                    max_turns: match payload.get("max_turns") {
                        Some(value) => value.as_u64().map(|turns| turns as u32),
                        None => previous.as_ref().and_then(|row| row.max_turns),
                    },
                    unlimited_run_budget,
                    base_branch: payload["base_branch"].as_str().map(str::to_string),
                    revision: 0,
                };
                let agent = self.controller.agents.global().unwrap_or_else(|_| {
                    crate::agents::AgentDefinition {
                        name: "worker".to_string(),
                        soul_md: String::new(),
                        system_prompt: String::new(),
                        model: String::new(),
                        planner_model: None,
                        editor_model: None,
                        tool_allow: Vec::new(),
                        scope: crate::agents::AgentScope::Global,
                    }
                });
                match self.controller.overrides.set(&override_, expected, &agent) {
                    Ok(saved) => ok(execution_payload(&saved)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostCardsCardReady => {
                let card_id = &parts[2];
                let action = &parts[3];
                self.card_action(card_id, action)
            }
        }
    }
}

fn execution_payload(row: &crate::overrides::ExecutionOverride) -> Value {
    // The API advertises support even when the row inherits the project
    // mode. Internal snapshots omit an inherited field for compatibility.
    let mut payload = json!(row);
    payload["unlimited_run_budget"] = json!(row.unlimited_run_budget);
    payload
}
