use super::{bad, ok, Api};
use crate::forge::connected::{CredentialOp, Selection};
use crate::forge::{ForgeKind, ProjectPatOp};
use crate::forge_instances::{ForgeInstances, InstanceKind};
use crate::forge_store::{ForgeLink, ForgeLinkKind};
use serde_json::{json, Value};
use std::borrow::Cow;

pub(super) const MAX_CREDENTIAL_BODY: usize = 16 * 1024;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveCredential {
    repository_key: String,
    token: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveCredential {
    repository_key: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectPatSave {
    origin: String,
    token: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectPatRemove {
    origin: String,
}

/// Write-only replacement body for the legacy secret surfaces. The value is
/// never returned by any response.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacySecretSave {
    value: String,
}

enum Provider {
    GitLab,
    GitHub,
    Connected(InstanceKind),
}

impl Provider {
    fn parse(value: Option<&Value>) -> Result<Self, &'static str> {
        match value {
            None => Ok(Self::GitLab),
            Some(value) => match value.as_str() {
                Some("gitlab") => Ok(Self::GitLab),
                Some("github") => Ok(Self::GitHub),
                Some("forgejo") => Ok(Self::Connected(InstanceKind::Forgejo)),
                Some("gitea") => Ok(Self::Connected(InstanceKind::Gitea)),
                Some("codeberg") => Ok(Self::Connected(InstanceKind::Codeberg)),
                _ => Err("Unknown forge provider."),
            },
        }
    }
}

fn api_link(link: &ForgeLink) -> Value {
    let mut row = json!(link);
    if let Some(provider) = link.connected_provider() {
        row["forge"] = json!(provider);
    }
    row
}

pub(super) fn api_links(links: &[ForgeLink]) -> Value {
    Value::Array(links.iter().map(api_link).collect())
}

impl Api {
    fn apply_project_pat(
        &self,
        kind: ForgeKind,
        project: &str,
        op: ProjectPatOp<'_>,
    ) -> Result<Value, String> {
        match kind {
            ForgeKind::GitLab => self.controller.gitlab_credential(project, op),
            ForgeKind::GitHub => self.controller.github_credential(project, op),
        }
    }

    pub(super) fn project_forge_credential(
        &self,
        kind: ForgeKind,
        project: &str,
        method: &str,
        path: &str,
        body: &str,
    ) -> (u16, String) {
        let change = || -> Result<Value, String> {
            if path.contains('?') {
                return Err(
                    "No query parameters are accepted for project forge credentials.".into(),
                );
            }
            match method {
                "GET" if body.is_empty() => {
                    self.apply_project_pat(kind, project, ProjectPatOp::Status)
                }
                "PUT" => {
                    let input: ProjectPatSave = serde_json::from_str(body)
                        .map_err(|_| "Expected a forge origin and a personal access token.")?;
                    self.apply_project_pat(
                        kind,
                        project,
                        ProjectPatOp::Save {
                            origin: &input.origin,
                            token: &input.token,
                        },
                    )
                }
                "POST" => {
                    let input: ProjectPatRemove =
                        serde_json::from_str(body).map_err(|_| "Expected a forge origin.")?;
                    self.apply_project_pat(
                        kind,
                        project,
                        ProjectPatOp::Remove {
                            origin: &input.origin,
                        },
                    )
                }
                _ => Err("No request body is accepted for project forge credential status.".into()),
            }
        };
        change().map_or_else(|err| bad(&err), ok)
    }

    /// Write-only management of a project's legacy GitLab token replacement.
    /// Status is presence-only; set and rotate take the value once; remove
    /// leaves a tombstone so the host environment never resumes silently.
    pub(super) fn gitlab_legacy_token(
        &self,
        project: &str,
        method: &str,
        path: &str,
        body: &str,
    ) -> (u16, String) {
        use crate::forge::LegacyTokenOp;
        let change = || -> Result<Value, String> {
            if path.contains('?') {
                return Err("No query parameters are accepted for the legacy GitLab token.".into());
            }
            match method {
                "GET" if body.is_empty() => {
                    let status = self
                        .controller
                        .gitlab_legacy_token(project, LegacyTokenOp::Status)?;
                    Ok(json!(status))
                }
                "DELETE" if body.is_empty() => {
                    let status = self
                        .controller
                        .gitlab_legacy_token(project, LegacyTokenOp::Remove)?;
                    Ok(json!(status))
                }
                "PUT" | "POST" => {
                    let input: LegacySecretSave = serde_json::from_str(body)
                        .map_err(|_| "Expected the stored GitLab token value.")?;
                    // The value is owned here and borrowed only inside this arm,
                    // so the borrow never outlives the parsed input.
                    let token = input.value;
                    let status = if method == "POST" {
                        self.controller
                            .gitlab_legacy_token(project, LegacyTokenOp::Rotate { token: &token })?
                    } else {
                        self.controller
                            .gitlab_legacy_token(project, LegacyTokenOp::Set { token: &token })?
                    };
                    Ok(json!(status))
                }
                _ => Err("No request body is accepted for this operation.".into()),
            }
        };
        change().map_or_else(|err| bad(&err), ok)
    }

    pub(super) fn connected_forge_credential(
        &self,
        project: &str,
        method: &str,
        path: &str,
        body: &str,
        upstream: Option<&str>,
    ) -> (u16, String) {
        if path.contains('?') {
            return bad("No query parameters are accepted for forge credentials.");
        }
        let (save, remove);
        let op = match method {
            "GET" if body.is_empty() => CredentialOp::Status,
            "PUT" => {
                save = match serde_json::from_str::<SaveCredential>(body) {
                    Ok(v) => v,
                    Err(_) => return bad("Expected a repository key and a forge API token."),
                };
                CredentialOp::Save {
                    repository_key: &save.repository_key,
                    token: &save.token,
                }
            }
            "POST" => {
                remove = match serde_json::from_str::<RemoveCredential>(body) {
                    Ok(v) => v,
                    Err(_) => return bad("Expected a repository key."),
                };
                CredentialOp::Remove {
                    repository_key: &remove.repository_key,
                }
            }
            _ => return bad("No request body is accepted for forge credential status."),
        };
        if let Some(id) = upstream {
            return self
                .controller
                .secondary_credential(project, id, op)
                .map_or_else(super::forge::upstream_error, ok);
        }
        self.connected_forge_instances()
            .and_then(|instances| {
                self.controller
                    .connected_forge_credential(project, &instances, op)
            })
            .map_or_else(|err| bad(&err), ok)
    }

    pub(super) fn connected_forge_instances(&self) -> Result<Cow<'_, ForgeInstances>, String> {
        #[cfg(test)]
        if let Some(instances) = &self.connected_forge_fixture {
            return instances
                .as_ref()
                .map(Cow::Borrowed)
                .map_err(|err| err.to_string());
        }
        ForgeInstances::from_env()
            .map(Cow::Owned)
            .map_err(|err| err.to_string())
    }

    pub(super) fn read_connected_forge(
        &self,
        project: &str,
        endpoint: &str,
        path: &str,
    ) -> (u16, String) {
        let read = || {
            let query = path.split_once('?').map(|(_, query)| query);
            let instances = self.connected_forge_instances()?;
            let kind = match endpoint {
                "whoami" if query.is_none() => {
                    return self.controller.connected_forge_account(project, &instances);
                }
                "issues" => ForgeLinkKind::Issue,
                "pulls" => ForgeLinkKind::MergeRequest,
                _ => {
                    return Err("No query parameters are accepted for account verification.".into())
                }
            };
            let page = match query {
                None => 1,
                Some(query) => query
                    .strip_prefix("page=")
                    .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
                    .and_then(|value| value.parse::<u32>().ok())
                    .filter(|value| *value > 0)
                    .ok_or("Use a positive page number.")?,
            };
            self.controller
                .connected_forge_items(project, &instances, kind, page)
        };
        match read() {
            Ok(value) => ok(value),
            Err(err) => bad(&err),
        }
    }

    pub(super) fn change_forge_link(&self, card: &str, body: &str, import: bool) -> (u16, String) {
        let change = || {
            let payload: Value =
                serde_json::from_str(body).map_err(|_| "Expected a forge item.")?;
            let fields = payload.as_object().ok_or("Expected a forge item.")?;
            if payload["repository_key"]
                .as_str()
                .is_some_and(|k| k.starts_with("upstream:"))
                && !fields.contains_key("upstream_id")
            {
                return Err("Choose the registered upstream for this repository.".into());
            }
            let provider = Provider::parse(fields.get("forge"))?;
            let kind = payload["kind"]
                .as_str()
                .and_then(ForgeLinkKind::parse)
                .ok_or("kind must be issue or merge_request")?;
            let iid = payload["iid"].as_u64().unwrap_or(0);
            if let Some(id) = fields.get("upstream_id") {
                if import
                    || fields.keys().any(|key| {
                        !matches!(
                            key.as_str(),
                            "upstream_id" | "repository_key" | "kind" | "iid"
                        )
                    })
                {
                    return Err("Unexpected secondary upstream action or field.".into());
                }
                return self
                    .controller
                    .link_secondary(
                        card,
                        id.as_str().ok_or("Choose an upstream.")?,
                        payload["repository_key"]
                            .as_str()
                            .ok_or("Choose a repository.")?,
                        kind,
                        iid,
                    )
                    .map(|link| api_link(&link));
            }
            let gitlab_project = payload["gitlab_project"].as_str().unwrap_or("");
            let project = payload["project_id"].as_str().unwrap_or("");
            let gitlab_origin = fields
                .get("gitlab_origin")
                .map(|value| value.as_str().ok_or("Expected a GitLab origin."))
                .transpose()?;
            match (provider, import) {
                (Provider::GitLab, false) => self
                    .controller
                    .forge_link_selected(card, kind, gitlab_project, iid, gitlab_origin)
                    .map(|link| api_link(&link)),
                (Provider::GitLab, true) => self
                    .controller
                    .forge_import_selected(project, kind, gitlab_project, iid, gitlab_origin)
                    .map(|(card, link)| json!({"card": card, "link": api_link(&link)})),
                (Provider::GitHub, false) => self
                    .controller
                    .link_github_feed_item(card, kind, iid)
                    .map(|link| api_link(&link)),
                (Provider::GitHub, true) => Err("GitHub item import is not supported.".into()),
                (Provider::Connected(provider), import) => {
                    if fields.keys().any(|field| match field.as_str() {
                        "forge" | "kind" | "iid" | "repository_key" => false,
                        "project_id" => !import,
                        _ => true,
                    }) {
                        return Err("Unexpected field in connected forge request.".into());
                    }
                    let selection = Selection {
                        provider,
                        kind,
                        iid,
                        repository_key: payload["repository_key"]
                            .as_str()
                            .filter(|key| !key.is_empty())
                            .ok_or("Reload the forge items to choose a connected repository.")?,
                    };
                    let instances = self.connected_forge_instances()?;
                    if import {
                        if project.is_empty() {
                            return Err("Choose a project to import into.".into());
                        }
                        if card != "new" {
                            let card = self
                                .controller
                                .board
                                .card(card)
                                .map_err(|err| err.to_string())?;
                            if card.project_id != project {
                                return Err(
                                    "The import project does not match the card's project.".into(),
                                );
                            }
                        }
                        self.controller
                            .import_connected_forge_item(project, &instances, selection)
                            .map(|(card, link)| json!({"card": card, "link": api_link(&link)}))
                    } else {
                        self.controller
                            .link_connected_forge_item(card, &instances, selection)
                            .map(|link| api_link(&link))
                    }
                }
            }
        };
        match change() {
            Ok(value) => (201, value.to_string()),
            Err(err) => bad(&err),
        }
    }
}
