use super::*;

impl Api {
    pub(super) fn handle_projects(
        &self,
        operation: crate::server::routes::Projects,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Projects::*;
        let routes::Call {
            method,
            parts,
            path,
            body,
            ..
        } = *call;
        match operation {
            GetProjectsProjectRunbooks => {
                let project = &parts[2];
                crate::recipes::runbook_catalog(&self.controller, project)
                    .map_or_else(|err| bad(&err), ok)
            }
            PostProjects => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(v) => v,
                    Err(_) => return bad("invalid JSON"),
                };
                let name = payload["name"].as_str().unwrap_or("");
                if self.controller.on_phone() {
                    // Phones keep the legacy private-workspace creation; a
                    // dedicated root is a desktop-controller concept.
                    if payload.get("root").is_some_and(|value| !value.is_null()) {
                        return bad("Project roots are not available on a phone controller.");
                    }
                    return self
                        .controller
                        .create_phone_project(name, None)
                        .map_or_else(|err| bad(&err), |project| (201, json!(project).to_string()));
                }
                match payload.get("root") {
                    None | Some(Value::Null) => {
                        // Absent (or null): legacy creation without a directory.
                        match self.controller.board.create_project(name) {
                            Ok(project) => {
                                (201, serde_json::to_string(&project).unwrap_or_default())
                            }
                            Err(err) => bad(&err.to_string()),
                        }
                    }
                    Some(Value::String(root)) => {
                        match self.controller.create_project_folder(name, root) {
                            Ok(project) => {
                                (201, serde_json::to_string(&project).unwrap_or_default())
                            }
                            Err(err) => match err {
                                crate::git_projects::CreateProjectFolderError::Conflict(
                                    message,
                                ) => conflict(&message),
                                crate::git_projects::CreateProjectFolderError::Refused(message) => {
                                    bad(&message)
                                }
                            },
                        }
                    }
                    Some(_) => bad("root must be a string or absent."),
                }
            }
            // One row per project for the Projects page. The browser does not read
            // cards, sessions and interactions per project. Unknown counts are null.
            GetProjectsSummary => match projects_summary(&self.controller, &self.repo_reads) {
                Ok(rows) => ok(json!(rows)),
                Err(err) => bad(&err),
            },
            GetProjectsProjectGoals => {
                let project = &parts[2];
                match crate::goals::project_view(&self.controller, project) {
                    Ok(rows) => ok(rows),
                    Err(err) => bad(&err),
                }
            }
            PostProjectsProjectGoals => {
                let project = &parts[2];
                let input = match serde_json::from_str(body) {
                    Ok(input) => input,
                    Err(err) => return bad(&err.to_string()),
                };
                match crate::goals::create(&self.controller, project, input) {
                    Ok(goal) => (201, goal.to_string()),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectRepoMap => {
                let project_id = &parts[2];
                let board = &self.controller.board;
                let project = match board.project(project_id) {
                    Ok(project) => project,
                    Err(crate::board::BoardError::NotFound(_)) => {
                        return not_found("project not found")
                    }
                    Err(error) => return bad(&error.to_string()),
                };
                let Some(directory) = project.directory else {
                    return ok(
                        json!({"status":"unavailable", "reason":"This project has no enrolled checkout."}),
                    );
                };
                let settings = match board.project_settings(project_id) {
                    Ok(settings) => settings,
                    Err(error) => return bad(&error.to_string()),
                };
                let budget = crate::repo_map::budget(settings.repo_map_budget, None);
                let sandbox = crate::sandbox::Sandbox {
                    settings,
                    state_dir: Some(self.controller.dir.clone()),
                    project: Some(project_id.to_string()),
                    read_only: true,
                    environment: None,
                    ..Default::default()
                };
                let view = crate::repo_map::get(
                    std::path::Path::new(&directory),
                    sandbox,
                    crate::repo_map::Focus::default(),
                    budget,
                    crate::repo_map::QUERY_WAIT,
                );
                ok(json!(view))
            }
            GetProjects => match self.controller.board.projects() {
                Ok(projects) => ok(json!(projects)),
                Err(err) => bad(&err.to_string()),
            },
            // Latest measured context occupancy for the project chat and cards,
            // and the recorded compactions of the cards. An unmeasured card
            // and a card without a compaction have no entry.
            GetProjectsProjectContext => {
                let project_id = &parts[2];
                let cards = match self.controller.board.cards(project_id) {
                    Ok(cards) => cards,
                    Err(err) => return bad(&err.to_string()),
                };
                let ids: Vec<String> = cards.into_iter().map(|card| card.id).collect();
                let usage = &self.controller.usage;
                match (
                    usage.context("chat", project_id),
                    usage.contexts("card", &ids),
                    self.controller.sessions.card_compactions(project_id),
                ) {
                    (Ok(chat), Ok(snapshots), Ok(compactions)) => {
                        let cards: serde_json::Map<String, Value> = snapshots
                            .into_iter()
                            .map(|snapshot| (snapshot.scope_id.clone(), json!(snapshot)))
                            .collect();
                        ok(json!({"chat": chat, "cards": cards, "compactions": compactions}))
                    }
                    (Err(err), ..) | (_, Err(err), _) => bad(&err),
                    (.., Err(err)) => bad(&err.to_string()),
                }
            }
            GetProjectsProjectStalled => {
                let project_id = &parts[2];
                let minutes = query_param(path, "minutes")
                    .and_then(|v| v.parse::<i64>().ok())
                    .unwrap_or(10)
                    .clamp(0, 24 * 60);
                match self
                    .controller
                    .stalled_cards(project_id, chrono::Duration::minutes(minutes))
                {
                    Ok(rows) => ok(json!(rows)),
                    Err(err) => bad(&err),
                }
            }
            // Bounded project activity page (3.03): one cursor read replaces the
            // per-card history fan-out. Viewer level, like the card event endpoint.
            GetProjectsProjectEvents => {
                let project_id = &parts[2];
                if self.controller.board.project(project_id).is_err() {
                    return not_found("project not found");
                }
                let cursor = |key: &str| -> Result<Option<i64>, String> {
                    match query_param(path, key) {
                        None => Ok(None),
                        Some(raw) => match raw.parse::<i64>() {
                            Ok(n) if n >= 0 => Ok(Some(n)),
                            _ => Err(format!(
                                "The {key} cursor must be a whole number of at least 0."
                            )),
                        },
                    }
                };
                let after = match cursor("after") {
                    Ok(v) => v,
                    Err(e) => return bad(&e),
                };
                let before = match cursor("before") {
                    Ok(v) => v,
                    Err(e) => return bad(&e),
                };
                let limit = match query_param(path, "limit") {
                    None => 100,
                    Some(raw) => match raw.parse::<i64>() {
                        Ok(n) if (1..=1000).contains(&n) => n,
                        _ => return bad("The limit must be a whole number from 1 to 1000."),
                    },
                };
                match self
                    .controller
                    .board
                    .project_events(project_id, after, before, limit)
                {
                    Ok(page) => ok(json!({
                        "events": page.events,
                        "total": page.total,
                        "has_older": page.has_older,
                        "has_newer": page.has_newer,
                    })),
                    Err(crate::board::BoardError::NotFound(_)) => not_found("project not found"),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetProjectsProjectAgents => {
                let project_id = &parts[2];
                match self.controller.agents.list_for_project_revised(project_id) {
                    Ok(agents) => ok(json!(crate::agents::revision_rows(agents))),
                    Err(err) => bad(&err),
                }
            }
            PostProjectsProjectAgents => {
                let project_id = &parts[2];
                let mut definition: crate::agents::AgentDefinition =
                    match serde_json::from_str(body) {
                        Ok(definition) => definition,
                        Err(err) => return bad(&err.to_string()),
                    };
                definition.scope = crate::agents::AgentScope::Project(project_id.to_string());
                if let Err(err) = self.controller.validate_agent_phase_targets(&definition) {
                    return bad(&err);
                }
                match self.controller.agents.upsert(&definition) {
                    Ok(agent) => (201, serde_json::to_string(&agent).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectSections => {
                let project_id = &parts[2];
                match self.controller.sections.list(project_id) {
                    Ok(sections) => ok(json!(sections)),
                    Err(err) => bad(&err),
                }
            }
            PostProjectsProjectSections => {
                let project_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let status = parse_card_status(payload["status"].as_str().unwrap_or("ready"));
                match self.controller.sections.create(
                    project_id,
                    payload["name"].as_str().unwrap_or(""),
                    status,
                    payload["position"].as_i64().unwrap_or(0) as i32,
                ) {
                    Ok(section) => (201, serde_json::to_string(&section).unwrap_or_default()),
                    Err(err) => bad(&err),
                }
            }
            PostProjectsClone => {
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let name = payload["name"].as_str().unwrap_or("");
                let url = payload["git_url"].as_str().unwrap_or("");
                if self.controller.on_phone() {
                    return self
                        .controller
                        .create_phone_project(name, Some(url))
                        .map_or_else(|err| bad(&err), |project| (201, json!(project).to_string()));
                }
                match crate::git_projects::clone(&self.controller.board, name, url) {
                    Ok(project) => (201, serde_json::to_string(&project).unwrap_or_default()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostProjectsProjectLocation => {
                let project_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let directory = payload["directory"].as_str().unwrap_or("");
                let create_agents_md = match payload.get("create_agents_md") {
                    Some(Value::Bool(value)) => *value,
                    None => false,
                    _ => return bad("create_agents_md must be a boolean"),
                };
                match payload.get("record_origin") {
                    Some(Value::Bool(true)) => {
                        if create_agents_md
                            || payload.get("initialize_git") == Some(&Value::Bool(true))
                        {
                            return bad(
                                "record_origin applies only to an existing Git checkout without other options",
                            );
                        }
                        return match crate::git_projects::locate_recording_origin(
                            &self.controller.board,
                            project_id,
                            directory,
                        ) {
                            Ok(project) => ok(json!(project)),
                            Err(err) => bad(&err.to_string()),
                        };
                    }
                    None | Some(Value::Bool(false)) => {}
                    _ => return bad("record_origin must be a boolean"),
                }
                match payload.get("initialize_git") {
                    Some(Value::Bool(true)) => {
                        return match self.controller.initialize_project_folder(
                            project_id,
                            directory,
                            create_agents_md,
                        ) {
                            Ok(project) => ok(json!(project)),
                            Err(err) => bad(&err),
                        };
                    }
                    None | Some(Value::Bool(false)) => {}
                    _ => return bad("initialize_git must be a boolean"),
                }
                if create_agents_md {
                    return match self.controller.locate_with_guidance(project_id, directory) {
                        Ok(project) => ok(json!(project)),
                        Err(err) => bad(&err),
                    };
                }
                if let Err(err) = self.controller.check_import(directory) {
                    return bad(&err);
                }
                match crate::git_projects::locate(&self.controller.board, project_id, directory) {
                    Ok(project) => ok(json!(project)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetProjectsProjectGitRemotes => {
                let project = match self.controller.board.project(parts[2]) {
                    Ok(project) => project,
                    Err(_) => return not_found("Project not found."),
                };
                match crate::git_projects::enrolled_remotes(&project) {
                    Some(remotes) => ok(json!(remotes)),
                    None => not_found("Enrolled Git checkout is unavailable."),
                }
            }
            GetProjectsProjectCards => {
                let project_id = &parts[2];
                match self.controller.board.cards(project_id) {
                    Ok(cards) => ok(json!(cards
                        .iter()
                        .map(|card| self.card_with_forge_wait(card))
                        .collect::<Vec<_>>())),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostProjectsProjectCards => {
                let project_id = &parts[2];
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
                    Ok(card) => (201, self.card_payload(&card).to_string()),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetProjectsProjectSettings => {
                let project_id = &parts[2];
                let board = &self.controller.board;
                let configuration = if method == "GET" {
                    board
                        .project_configuration(project_id)
                        .map_err(|error| error.to_string())
                } else {
                    let mut payload =
                        match serde_json::from_str::<serde_json::Map<String, Value>>(body) {
                            Ok(payload) => payload,
                            Err(err) => return bad(&err.to_string()),
                        };
                    if self.controller.on_phone() {
                        if payload
                            .get("formatters")
                            .is_some_and(|value| value != &json!({}) && value != &json!([]))
                            || payload.get("verification_command").is_some_and(|value| {
                                !value.is_null()
                                    && value.as_str().is_none_or(|s| !s.trim().is_empty())
                            })
                        {
                            return bad(crate::platform::PHONE_REFUSAL);
                        }
                        payload.remove("formatters");
                        payload.remove("verification_command");
                    }
                    let mode = match payload.remove("publish_policy") {
                        Some(value) => match value.as_str().and_then(crate::policy::Policy::from_key) {
                            Some(mode) => Some(mode),
                            None => return bad("publish_policy must be patch_only, draft_pr, approval, or auto_merge"),
                        },
                        None => None,
                    };
                    if payload.contains_key("auto_review_binding") {
                        return bad("auto_review_binding is set by the controller.");
                    }
                    if payload.contains_key("auto_retry_mark") {
                        return bad("auto_retry_mark is set by the controller.");
                    }
                    let reviewer = match payload.get("auto_review_profile") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(id)) => Some(id.to_owned()),
                        Some(_) => return bad("auto_review_profile must be a profile ID or null."),
                    };
                    let partial = method == "PATCH";
                    let update_binding = !partial || payload.contains_key("auto_review_profile");
                    let update = |binding| {
                        board
                            .update_project_configuration_and_policy(
                                project_id,
                                mode,
                                |instructions, settings, fmt| {
                                    let mut payload = payload;
                                    // A replacement keeps the saved choice.
                                    payload
                                        .entry("auto_retry")
                                        .or_insert_with(|| json!(settings.auto_retry));
                                    apply_project_settings(
                                        instructions,
                                        settings,
                                        fmt,
                                        payload,
                                        partial,
                                    )?;
                                    if update_binding {
                                        settings.auto_review_binding = binding;
                                    }
                                    Ok(())
                                },
                            )
                            .map_err(|error| error.to_string())
                    };
                    if let Some(id) = reviewer {
                        self.controller.agents.with_definition_bindings(|| {
                            let (_, _, binding) =
                                self.controller.auto_review_identity(project_id, &id)?;
                            update(Some(binding))
                        })
                    } else {
                        update(None)
                    }
                };
                let (instructions, settings, formatters) = match configuration {
                    Ok(configuration) => configuration,
                    Err(error) => return bad(&error),
                };
                let policy = match board.publication_mode(project_id) {
                    Ok(policy) => policy.key(),
                    Err(error) => return bad(&error.to_string()),
                };
                let effective_sandbox = crate::sandbox::Sandbox {
                    settings: settings.clone(),
                    state_dir: Some(self.controller.dir.clone()),
                    project: Some(project_id.to_string()),
                    ..Default::default()
                }
                .effective();
                ok(json!({
                    "effective_sandbox": effective_sandbox,
                    "project_id": project_id,
                    "git_base": !self.controller.folder_project(project_id),
                    "git_subfolder": self.controller.subfolder_project(project_id),
                    "policy": policy,
                    "publish_policy": policy,
                    "enforced_by": "controller",
                    "instructions": instructions,
                    "offline": settings.offline,
                    "local_only": settings.local_only,
                    "plan_mode": settings.plan_mode,
                    "auto_triage": settings.auto_triage,
                    "auto_dispatch": settings.auto_dispatch,
                    "auto_retry": settings.auto_retry,
                    "session_naming_enabled": settings.session_naming_enabled,
                    "max_turns": settings.max_turns,
                    "unlimited_run_budget": settings.unlimited_run_budget,
                    "max_minutes": settings.max_minutes,
                    "max_cost_usd": settings.max_cost_usd,
                    "auto_review_profile": settings.auto_review_profile,
                    "repo_map_budget": settings.repo_map_budget,
                    "verification_command": settings.verification_command,
                    "sandbox": settings.sandbox,
                    "transfers": settings.transfers,
                    "formatters": formatters,
                }))
            }
            GetProjectsIdSpending => {
                let id = &parts[2];
                if let Err(err) = self.controller.board.project(id) {
                    return not_found(&err.to_string());
                }
                let result = if method == "PUT" {
                    serde_json::from_str(body)
                        .map_err(|e| e.to_string())
                        .and_then(|limits| {
                            crate::spending::save_project(&self.controller, id, &limits)
                        })
                } else {
                    crate::spending::project_view(&self.controller, id)
                };
                result.map_or_else(|err| bad(&err), ok)
            }
            GetProjectsIdSpendingCards => {
                let id = &parts[2];
                if let Err(err) = self.controller.board.project(id) {
                    return not_found(&err.to_string());
                }
                crate::spending::board_view(&self.controller, id).map_or_else(|err| bad(&err), ok)
            }
            GetProjectsIdSpendingChat => {
                let id = &parts[2];
                if let Err(err) = self.controller.board.project(id) {
                    return not_found(&err.to_string());
                }
                crate::spending::session_view(&self.controller, id, &format!("chat:{id}"))
                    .map_or_else(|err| bad(&err), ok)
            }
        }
    }
}
