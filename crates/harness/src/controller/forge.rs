use super::*;

impl Controller {
    /// Read GitLab settings without resolving or returning a credential.
    pub fn forge_settings(&self, project_id: &str) -> Result<ForgeSettings, String> {
        self.forge.settings(project_id)
    }

    pub fn save_forge_settings(&self, settings: &ForgeSettings) -> Result<ForgeSettings, String> {
        let previous = self.forge.settings(&settings.project_id)?;
        let saved = self.forge.save_settings(settings)?;
        // Only verify an actual reference change. An unrelated save must
        // not test an old variable after the operator has switched to a PAT.
        if let Some(variable) = saved
            .token_var
            .as_ref()
            .filter(|value| previous.token_var.as_ref() != Some(*value))
        {
            let identity = self.gitlab_verify_legacy(&saved.project_id, variable)?;
            let mut confirmed = saved.clone();
            confirmed.account = Some(identity.username);
            return self.forge.save_settings(&confirmed);
        }
        Ok(saved)
    }

    /// Link a card to a GitLab issue or merge request that already exists.
    pub fn forge_link(
        &self,
        card_id: &str,
        kind: ForgeLinkKind,
        gitlab_project: &str,
        iid: u64,
    ) -> Result<ForgeLink, String> {
        self.forge_link_selected(card_id, kind, gitlab_project, iid, None)
    }

    pub(crate) fn forge_link_selected(
        &self,
        card_id: &str,
        kind: ForgeLinkKind,
        gitlab_project: &str,
        iid: u64,
        origin: Option<&str>,
    ) -> Result<ForgeLink, String> {
        if gitlab_project.starts_with(crate::forge_store::CONNECTED_KEY_PREFIX)
            || gitlab_project.starts_with("upstream:")
        {
            return Err("This project key is reserved for connected forge links.".into());
        }
        let card = self.board.card(card_id).map_err(|err| err.to_string())?;
        let client = self.gitlab_client(&card.project_id, None)?;
        if origin.is_some_and(|origin| !client.permits_link_url(origin)) {
            return Err("The GitLab origin changed. Reload the items and choose again.".into());
        }
        let item = match kind {
            ForgeLinkKind::Issue => {
                let issue = client
                    .issue(gitlab_project, iid)
                    .map_err(|err| err.to_string())?;
                serde_json::json!({
                    "iid": issue.iid, "title": issue.title, "state": issue.state,
                    "web_url": issue.web_url, "author": {"username": issue.author}
                })
            }
            ForgeLinkKind::MergeRequest => {
                let request = client
                    .merge_request(gitlab_project, iid)
                    .map_err(|err| err.to_string())?;
                serde_json::json!({
                    "iid": request.iid, "title": request.title, "state": request.state,
                    "web_url": request.web_url, "author": {"username": request.author}
                })
            }
        };
        self.forge
            .link(&crate::forge_store::link_payload(
                card_id,
                &card.project_id,
                kind,
                gitlab_project,
                &item,
            ))
            .map_err(|err| err.to_string())
    }

    pub fn forge_links_for_card(&self, card_id: &str) -> Result<Vec<ForgeLink>, String> {
        self.forge
            .links_for_card(card_id)
            .map_err(|err| err.to_string())
    }

    pub fn forge_links_for_project(&self, project_id: &str) -> Result<Vec<ForgeLink>, String> {
        self.forge
            .links_for_project(project_id)
            .map_err(|err| err.to_string())
    }

    pub fn forge_unlink(&self, link_id: &str) -> Result<(), String> {
        self.forge.unlink(link_id).map_err(|err| err.to_string())
    }

    /// Create a card from a GitLab issue or merge request and link it. The
    /// remote description is quoted as untrusted source text.
    pub fn forge_import(
        &self,
        project_id: &str,
        kind: ForgeLinkKind,
        gitlab_project: &str,
        iid: u64,
    ) -> Result<(crate::board::Card, ForgeLink), String> {
        self.forge_import_selected(project_id, kind, gitlab_project, iid, None)
    }

    pub(crate) fn forge_import_selected(
        &self,
        project_id: &str,
        kind: ForgeLinkKind,
        gitlab_project: &str,
        iid: u64,
        origin: Option<&str>,
    ) -> Result<(crate::board::Card, ForgeLink), String> {
        if gitlab_project.starts_with(crate::forge_store::CONNECTED_KEY_PREFIX)
            || gitlab_project.starts_with("upstream:")
        {
            return Err("This project key is reserved for connected forge links.".into());
        }
        let client = self.gitlab_client(project_id, None)?;
        if origin.is_some_and(|origin| !client.permits_link_url(origin)) {
            return Err("The GitLab origin changed. Reload the items and choose again.".into());
        }
        let item = match kind {
            ForgeLinkKind::Issue => {
                let issue = client
                    .issue(gitlab_project, iid)
                    .map_err(|err| err.to_string())?;
                serde_json::json!({
                    "iid": issue.iid, "title": issue.title, "state": issue.state,
                    "web_url": issue.web_url, "author": {"username": issue.author},
                    "description": issue.description, "labels": issue.labels
                })
            }
            ForgeLinkKind::MergeRequest => {
                let request = client
                    .merge_request(gitlab_project, iid)
                    .map_err(|err| err.to_string())?;
                serde_json::json!({
                    "iid": request.iid, "title": request.title, "state": request.state,
                    "web_url": request.web_url, "author": {"username": request.author},
                    "description": request.description, "labels": request.labels
                })
            }
        };
        let title = item["title"].as_str().unwrap_or("").to_string();
        if title.trim().is_empty() {
            return Err(format!("{kind:?} {iid} has no title to import"));
        }
        let labels = crate::forge_store::labels_of(&item);
        let body = crate::forge_store::import_body(kind, &item);
        let priority = if labels.iter().any(|l| l == "critical") {
            1
        } else if labels.iter().any(|l| l == "high") {
            3
        } else {
            5
        };
        let card = self
            .board
            .create_card(project_id, &title, &body, priority, &[])
            .map_err(|err| err.to_string())?;
        let link = self
            .forge
            .link(&crate::forge_store::link_payload(
                &card.id,
                project_id,
                kind,
                gitlab_project,
                &item,
            ))
            .map_err(|err| err.to_string())?;
        let _ = self.notifications.append(
            crate::notifications::NotificationKind::Dispatched,
            "Forge import",
            &format!("Card {0} linked to {kind:?} !{1}", card.id, iid),
            Some(&card.id),
            None,
        );
        Ok((card, link))
    }

    /// Refresh link state from GitLab and post a completion comment when a
    /// linked card reaches done. Comments post once per card per verdict.
    pub fn forge_sync(&self, project_id: &str) -> Result<Vec<serde_json::Value>, String> {
        let links: Vec<_> = self
            .forge_links_for_project(project_id)?
            .into_iter()
            .filter(|link| {
                !link.id.starts_with("flnk-published-")
                    && !link.web_url.starts_with("https://github.com/")
                    && link.connected_provider().is_none()
                    && !link.gitlab_project.starts_with("upstream:")
            })
            .collect();
        if links.is_empty() {
            return Ok(vec![]);
        }
        let client = self.gitlab_client(project_id, None)?;
        let mut out = Vec::new();
        for link in links {
            if !client.permits_link_url(&link.web_url) {
                let mut row = crate::forge_store::link_view(&link);
                row["suggest"] = serde_json::json!(
                    "Link not synced. It does not match the project's current GitLab origin."
                );
                out.push(row);
                continue;
            }
            let item = match link.kind {
                ForgeLinkKind::Issue => {
                    let issue = client
                        .issue(&link.gitlab_project, link.iid)
                        .map_err(|err| err.to_string())?;
                    serde_json::json!({"iid": issue.iid, "title": issue.title, "state": issue.state, "web_url": issue.web_url})
                }
                ForgeLinkKind::MergeRequest => {
                    let request = client
                        .merge_request(&link.gitlab_project, link.iid)
                        .map_err(|err| err.to_string())?;
                    serde_json::json!({"iid": request.iid, "title": request.title, "state": request.state, "web_url": request.web_url})
                }
            };
            let updated = self
                .forge
                .link(&crate::forge_store::link_payload(
                    &link.card_id,
                    &link.project_id,
                    link.kind,
                    &link.gitlab_project,
                    &serde_json::json!({
                        "iid": link.iid, "title": item["title"], "state": item["state"],
                        "web_url": item["web_url"]
                    }),
                ))
                .map_err(|err| err.to_string())?;
            let mut row = crate::forge_store::link_view(&updated);
            let card_state = self.board.card(&link.card_id).map(|card| card.status).ok();
            let done = card_state == Some(crate::board::CardStatus::Done);
            let remote_closed = updated.state == "closed" || updated.state == "merged";
            if done && !remote_closed && !client.can_comment() {
                row["suggest"] = serde_json::json!(
                    "No completion comment posted. This sync uses glab for reads only."
                );
            } else if done && !remote_closed {
                let detail = format!("Entropy completed the work for this item.");
                client
                    .comment(
                        &link.gitlab_project,
                        match link.kind {
                            ForgeLinkKind::Issue => crate::gitlab::ForgeItem::Issue,
                            ForgeLinkKind::MergeRequest => crate::gitlab::ForgeItem::MergeRequest,
                        },
                        link.iid,
                        &crate::forge_store::completion_comment(&link.card_id, true, &detail),
                    )
                    .map_err(|err| err.to_string())?;
                row["comment_posted"] = serde_json::json!(true);
            }
            if remote_closed && card_state != Some(crate::board::CardStatus::Done) {
                row["suggest"] = serde_json::json!("remote item closed while the card is not done");
            }
            out.push(row);
        }
        Ok(out)
    }
}
