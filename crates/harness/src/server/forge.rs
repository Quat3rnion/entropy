use super::*;

impl Api {
    pub(super) fn handle_forge(
        &self,
        operation: crate::server::routes::Forge,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Forge::*;
        let routes::Call {
            method,
            parts,
            path,
            body,
            ..
        } = *call;
        match operation {
            GetProjectsProjectForge => {
                let project_id = &parts[2];
                match self.controller.forge_settings(project_id) {
                    Ok(mut settings) => {
                        // The variable name is for those who can change it.
                        if self.auth_required()
                            && !self
                                .approval_principal_role(call.token)
                                .ok()
                                .flatten()
                                .is_some_and(|role| role >= crate::auth::Role::Operator)
                        {
                            settings.token_var = None;
                        }
                        ok(json!(settings))
                    }
                    Err(err) => bad(&err),
                }
            }
            PutProjectsProjectForge => {
                let project_id = &parts[2];
                let payload: Value = match serde_json::from_str(body) {
                    Ok(value) => value,
                    Err(err) => return bad(&err.to_string()),
                };
                let current = match self.controller.forge_settings(project_id) {
                    Ok(current) => current,
                    Err(err) => return bad(&err),
                };
                let settings = crate::forge_store::ForgeSettings {
                    project_id: project_id.to_string(),
                    gitlab_project: payload["gitlab_project"].as_str().map(str::to_string),
                    token_var: payload["token_var"].as_str().map(str::to_string),
                    account: current.account,
                    default_branch: payload["default_branch"].as_str().map(str::to_string),
                    updated_at: current.updated_at,
                };
                match self.controller.save_forge_settings(&settings) {
                    Ok(saved) => ok(json!(saved)),
                    Err(err) => bad(&err),
                }
            }
            GetForgeWhoami => {
                let project = query_param(path, "project").unwrap_or_default();
                match self.controller.gitlab_client(&project, None) {
                    Ok(client) => match client.whoami() {
                        Ok(identity) => ok(json!(identity)),
                        Err(err) => bad(&err.to_string()),
                    },
                    Err(err) => bad(&err),
                }
            }
            GetForgeProjects => {
                let project = query_param(path, "project").unwrap_or_default();
                let page = query_param(path, "page")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                let search = query_param(path, "search");
                match self.controller.gitlab_client(&project, None) {
                    Ok(client) => match client.projects(search.as_deref(), page) {
                        Ok((items, next)) => ok(json!({"items": items, "next": next})),
                        Err(err) => bad(&err.to_string()),
                    },
                    Err(err) => bad(&err),
                }
            }
            GetForgeIssues => {
                let project = query_param(path, "project").unwrap_or_default();
                let gitlab = query_param(path, "gitlab_project").unwrap_or_default();
                let page = query_param(path, "page")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                let state = query_param(path, "state").unwrap_or_else(|| "all".into());
                let labels = query_param(path, "labels");
                if let Some(refused) = self.unsaved_gitlab_project(&project, &gitlab) {
                    return refused;
                }
                match self.controller.gitlab_client(&project, None) {
                    Ok(client) => match client.issues(&gitlab, &state, labels.as_deref(), page) {
                        Ok((items, next)) => ok(json!({"items": items, "next": next})),
                        Err(err) => bad(&err.to_string()),
                    },
                    Err(err) => bad(&err),
                }
            }
            GetForgeMergeRequests => {
                let project = query_param(path, "project").unwrap_or_default();
                let gitlab = query_param(path, "gitlab_project").unwrap_or_default();
                let page = query_param(path, "page")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                let state = query_param(path, "state").unwrap_or_else(|| "all".into());
                if let Some(refused) = self.unsaved_gitlab_project(&project, &gitlab) {
                    return refused;
                }
                match self.controller.gitlab_client(&project, None) {
                    Ok(client) => match client.merge_requests(&gitlab, &state, page) {
                        Ok((items, next)) => ok(json!({"items": items, "next": next})),
                        Err(err) => bad(&err.to_string()),
                    },
                    Err(err) => bad(&err),
                }
            }
            GetForgeComments => {
                let project = query_param(path, "project").unwrap_or_default();
                let gitlab = query_param(path, "gitlab_project").unwrap_or_default();
                let page = query_param(path, "page")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                if let Some(refused) = self.unsaved_gitlab_project(&project, &gitlab) {
                    return refused;
                }
                let kind = query_param(path, "kind").unwrap_or_else(|| "issue".into());
                let iid: u64 = match query_param(path, "iid").and_then(|v| v.parse().ok()) {
                    Some(value) => value,
                    None => return bad("iid must be a number"),
                };
                let Some(kind) = crate::forge_store::ForgeLinkKind::parse(&kind) else {
                    return bad("kind must be issue or merge_request");
                };
                match self.controller.gitlab_client(&project, None) {
                    Ok(client) => {
                        let item = match kind {
                            crate::forge_store::ForgeLinkKind::Issue => {
                                crate::gitlab::ForgeItem::Issue
                            }
                            crate::forge_store::ForgeLinkKind::MergeRequest => {
                                crate::gitlab::ForgeItem::MergeRequest
                            }
                        };
                        match client.comments(&gitlab, item, iid, page) {
                            Ok((items, next)) => ok(json!({"items": items, "next": next})),
                            Err(err) => bad(&err.to_string()),
                        }
                    }
                    Err(err) => bad(&err),
                }
            }
            GetForgeBranches => {
                let project = query_param(path, "project").unwrap_or_default();
                let gitlab = query_param(path, "gitlab_project").unwrap_or_default();
                let page = query_param(path, "page")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                match self.controller.gitlab_client(&project, None) {
                    Ok(client) => match client.branches(&gitlab, page) {
                        Ok((items, next)) => ok(json!({"items": items, "next": next})),
                        Err(err) => bad(&err.to_string()),
                    },
                    Err(err) => bad(&err),
                }
            }
            PostCardsCardForgeLink => self.change_forge_link(parts[2], body, false),
            PostCardsCardForgeImport => self.change_forge_link(parts[2], body, true),
            GetCardsCardForge => {
                let card_id = &parts[2];
                match self.controller.forge_links_for_card(card_id) {
                    Ok(links) => ok(connected_forge::api_links(&links)),
                    Err(err) => bad(&err),
                }
            }
            GetCardsCardForgeActivity => {
                let card_id = &parts[2];
                match crate::forge_feed::activity_for_card(
                    &self.controller.board,
                    &self.controller.forge,
                    card_id,
                ) {
                    Ok(events) => ok(json!(events)),
                    Err(err) => bad(&err),
                }
            }
            PostCardsCardForgeActivityEventRead => {
                let card_id = &parts[2];
                let event = &parts[5];
                match self.controller.forge.mark_feed_read(card_id, event) {
                    Ok(true) => ok(json!({"read": true})),
                    Ok(false) => not_found("No such forge event on this card"),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectForgeActivity => {
                let project_id = &parts[2];
                match self.controller.feed_settings(project_id) {
                    Ok(settings) => ok(json!(settings)),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectForgeSource => {
                let project_id = &parts[2];
                match self
                    .connected_forge_instances()
                    .and_then(|instances| self.controller.forge_feed_source(project_id, &instances))
                {
                    Ok(source) => ok(source),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectForgeConnectedAccount => {
                self.read_connected_forge(parts[2], "whoami", path)
            }
            GetProjectsProjectForgeConnectedItems => {
                self.read_connected_forge(parts[2], parts[5], path)
            }
            ProjectsProjectForgeConnectedCredential => {
                self.connected_forge_credential(parts[2], method, path, body, None)
            }
            ProjectsProjectForgeGitlabCredential => self.project_forge_credential(
                crate::forge::ForgeKind::GitLab,
                parts[2],
                method,
                path,
                body,
            ),
            ProjectsProjectForgeGitlabLegacyToken => {
                self.gitlab_legacy_token(parts[2], method, path, body)
            }
            GetProjectsProjectForgeGithubIssues => {
                let project_id = &parts[2];
                let items = &parts[5];
                let kind = match *items {
                    "issues" => crate::forge_store::ForgeLinkKind::Issue,
                    "pulls" => crate::forge_store::ForgeLinkKind::MergeRequest,
                    _ => return not_found("Unknown GitHub item list"),
                };
                let page = query_param(path, "page")
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(1);
                match self.controller.github_feed_items(project_id, kind, page) {
                    Ok(items) => ok(items),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectForgeGithubWhoami => self
                .controller
                .github_account(parts[2])
                .map_or_else(|err| bad(&err), ok),
            ProjectsProjectForgeGithubCredential => self.project_forge_credential(
                crate::forge::ForgeKind::GitHub,
                parts[2],
                method,
                path,
                body,
            ),
            PutProjectsProjectForgeActivity => {
                let project_id = &parts[2];
                let Ok(settings) = serde_json::from_str(body) else {
                    return bad("Expected forge activity settings");
                };
                match self.controller.save_feed_settings(project_id, &settings) {
                    Ok(settings) => ok(json!(settings)),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectForgePeople => {
                let project_id = &parts[2];
                match self.controller.feed_people(project_id) {
                    Ok(people) => ok(people),
                    Err(err) => bad(&err),
                }
            }
            PostProjectsProjectForgePeopleValidate => {
                let project_id = &parts[2];
                let value: Value = serde_json::from_str(body).unwrap_or_default();
                match self.controller.feed_validate_user(
                    project_id,
                    value["host"].as_str().unwrap_or(""),
                    value["username"].as_str().unwrap_or(""),
                ) {
                    Ok(person) => ok(json!(person)),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectForgeLinks => {
                let project_id = &parts[2];
                match self.controller.forge_links_for_project(project_id) {
                    Ok(links) => ok(connected_forge::api_links(&links)),
                    Err(err) => bad(&err),
                }
            }
            GetProjectsProjectForgeUpstreams => {
                let project_id = &parts[2];
                match self.controller.forge_upstreams(project_id) {
                    Ok(upstreams) => ok(json!(upstreams)),
                    Err(err) => upstream_error(err),
                }
            }
            PostProjectsProjectForgeUpstreams => {
                let project_id = &parts[2];
                let input: crate::forge_upstreams::UpstreamInput = match serde_json::from_str(body)
                {
                    Ok(input) => input,
                    Err(err) => return bad(&err.to_string()),
                };
                match self.controller.add_forge_upstream(project_id, &input) {
                    Ok(upstream) => (201, upstream.to_string()),
                    Err(err) => upstream_error(err),
                }
            }
            UpstreamCredential => {
                self.connected_forge_credential(parts[2], method, path, body, Some(parts[5]))
            }
            UpstreamItems => {
                let page = match query_param(path, "page") {
                    None => 1,
                    Some(raw) => match raw.parse::<u64>() {
                        Ok(n) if n > 0 => n,
                        _ => return bad("Use a positive page number."),
                    },
                };
                let kind = if parts[6] == "issues" {
                    crate::forge_store::ForgeLinkKind::Issue
                } else {
                    crate::forge_store::ForgeLinkKind::MergeRequest
                };
                self.controller
                    .secondary_items(parts[2], parts[5], kind, page)
                    .map_or_else(upstream_error, ok)
            }
            DeleteProjectsProjectForgeUpstreamId => {
                let project_id = &parts[2];
                let id = &parts[5];
                match self.controller.delete_forge_upstream(project_id, id) {
                    Ok(()) => ok(json!({"id": id, "deleted": true})),
                    Err(err) => upstream_error(err),
                }
            }
            DeleteForgeLinksId => {
                let id = &parts[3];
                match self.controller.forge_unlink(id) {
                    Ok(()) => ok(json!({"id": id, "deleted": true})),
                    Err(err) => bad(&err),
                }
            }
            PostProjectsProjectForgeSync => {
                let project_id = &parts[2];
                match self.controller.forge_sync(project_id) {
                    Ok(rows) => ok(json!(rows)),
                    Err(err) => bad(&err),
                }
            }
        }
    }
}

impl Api {
    /// The credential can see more than one GitLab project. Items are read only
    /// from the one that is saved for this Entropy project.
    fn unsaved_gitlab_project(&self, project: &str, gitlab: &str) -> Option<(u16, String)> {
        match self.controller.forge_settings(project) {
            Ok(settings) if settings.gitlab_project.as_deref() == Some(gitlab) => None,
            Ok(_) => Some((
                403,
                json!({"error": "Save this GitLab project in the project settings first."})
                    .to_string(),
            )),
            Err(err) => Some(bad(&err)),
        }
    }
}

/// Map a refused upstream operation onto its HTTP status: policy errors are
/// 400, taken identities are 409, and absent projects or upstreams are 404.
pub(super) fn upstream_error(err: crate::forge_upstreams::UpstreamError) -> (u16, String) {
    use crate::forge_upstreams::UpstreamError;
    match err {
        UpstreamError::Invalid(err) => bad(&err),
        UpstreamError::Conflict(err) => (409, json!({"error": err}).to_string()),
        UpstreamError::Missing(err) => not_found(&err),
    }
}
