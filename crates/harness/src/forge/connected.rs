//! Project-scoped reads and explicit card links for Gitea-compatible forges.

use super::gitea_api::{ApiError, GiteaApi};
use crate::board::{Card, Project};
use crate::controller::Controller;
use crate::forge_credentials::ForgeCredentials;
use crate::forge_instances::{ForgeInstances, InstanceKind, MatchedForge, OriginError};
use crate::forge_store::{link_payload, ForgeLink, ForgeLinkKind, CONNECTED_KEY_PREFIX};
use crate::git_projects::{enrolled_origin, legacy_checkout_origins, EnrolledOriginError};
use serde_json::{json, Value};

fn provider_key(kind: InstanceKind) -> &'static str {
    match kind {
        InstanceKind::Forgejo => "forgejo",
        InstanceKind::Gitea => "gitea",
        InstanceKind::Codeberg => "codeberg",
    }
}

fn provider_name(kind: InstanceKind) -> &'static str {
    match kind {
        InstanceKind::Forgejo => "Forgejo",
        InstanceKind::Gitea => "Gitea",
        InstanceKind::Codeberg => "Codeberg",
    }
}

fn path_segment(kind: ForgeLinkKind) -> &'static str {
    match kind {
        ForgeLinkKind::Issue => "issues",
        ForgeLinkKind::MergeRequest => "pulls",
    }
}

fn resolve<'a>(
    project: &Project,
    instances: &'a ForgeInstances,
) -> Result<Option<MatchedForge<'a>>, String> {
    match enrolled_origin(project).map_err(|err| err.to_string())? {
        Some(origin) => instances.resolve(&origin).map_err(|err| err.to_string()),
        None => Ok(None),
    }
}

fn repository_url(source: &MatchedForge<'_>) -> url::Url {
    let mut url = source.instance().as_url().clone();
    url.path_segments_mut()
        .expect("a validated HTTPS or fixture base has path segments")
        .pop_if_empty()
        .extend(source.repo().segments());
    url
}

fn repository_key(source: &MatchedForge<'_>) -> String {
    format!(
        "{CONNECTED_KEY_PREFIX}{}:{}",
        provider_key(source.kind()),
        repository_url(source)
    )
}

const REPOSITORY_CHANGED: &str =
    "The connected repository has changed. Reload the forge items and choose again.";

pub(crate) enum CredentialOp<'a> {
    Status,
    Save {
        repository_key: &'a str,
        token: &'a str,
    },
    Remove {
        repository_key: &'a str,
    },
}

pub(crate) struct Selection<'a> {
    pub(crate) provider: InstanceKind,
    pub(crate) repository_key: &'a str,
    pub(crate) kind: ForgeLinkKind,
    pub(crate) iid: u64,
}

impl Selection<'_> {
    fn check(&self, source: &MatchedForge<'_>) -> Result<(), String> {
        if source.kind() != self.provider {
            return Err("The forge provider does not match the project's connected forge.".into());
        }
        if repository_key(source) != self.repository_key {
            return Err(REPOSITORY_CHANGED.into());
        }
        Ok(())
    }
}

pub(crate) fn source_view(
    project: &Project,
    instances: &ForgeInstances,
) -> Result<Option<Value>, String> {
    let known = |url: &str| {
        instances.recognizes_origin_host(url)
            || url.split_once(':').is_some_and(|(name, path)| {
                super::safe_part(name)
                    && !path.starts_with("//")
                    && instances.recognizes_origin_host(&format!("git@{url}"))
            })
    };
    let origin = match enrolled_origin(project) {
        Ok(origin) => origin,
        Err(err @ EnrolledOriginError::Ambiguous) => return Err(err.to_string()),
        Err(EnrolledOriginError::Unavailable) => None,
    };
    let source = match origin {
        Some(ref origin) => match instances.resolve(origin) {
            Ok(source) => source,
            Err(err) if known(origin) => return Err(err.to_string()),
            Err(_) => None,
        },
        None => None,
    };
    let Some(source) = source else {
        // Ancestor checkout origins and Git rewrites can veto legacy
        // fallback, but cannot authorize a connected request.
        if project.git_url.is_none()
            && legacy_checkout_origins(project)
                .is_ok_and(|(raw, effective)| known(&effective) || raw.iter().any(|url| known(url)))
        {
            return Err(OriginError.to_string());
        }
        if origin.is_some_and(|url| known(&url)) {
            return Err(OriginError.to_string());
        }
        return Ok(None);
    };
    Ok(Some(json!({
        "forge": provider_key(source.kind()),
        "instance": source.instance().as_url().as_str(),
        "repository": source.repo().segments().join("/"),
        "repository_key": repository_key(&source),
    })))
}

fn require_source<'a>(
    project: &Project,
    instances: &'a ForgeInstances,
) -> Result<MatchedForge<'a>, String> {
    resolve(project, instances)?.ok_or_else(|| "The project has no connected forge.".into())
}

fn text(value: &Value, limit: usize) -> Option<String> {
    let raw = value.as_str()?.trim();
    let limited: String = raw.chars().take(limit).collect();
    Some(crate::traces::TraceStore::redact(&limited))
}

fn valid_number(iid: u64) -> bool {
    // The panel parses JSON numbers as JavaScript numbers. Refuse any value
    // it cannot round-trip exactly rather than selecting the wrong item.
    (1..=(1 << 53) - 1).contains(&iid)
}

fn item_view(source: &MatchedForge<'_>, kind: ForgeLinkKind, raw: &Value) -> Option<Value> {
    let iid = raw["number"].as_u64().filter(|iid| valid_number(*iid))?;
    let mut url = repository_url(source);
    url.path_segments_mut()
        .expect("a validated repository URL has path segments")
        .extend([path_segment(kind), &iid.to_string()]);
    let state = match (kind, raw["merged"].as_bool(), raw["state"].as_str()) {
        (ForgeLinkKind::MergeRequest, Some(true), _) => "merged",
        (_, _, Some("open")) => "opened",
        (_, _, Some("closed")) => "closed",
        _ => "unknown",
    };
    let labels: Vec<_> = raw["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .take(100)
        .filter_map(|label| text(&label["name"], 128))
        .collect();
    Some(json!({
        "iid": iid,
        "title": text(&raw["title"], 256).unwrap_or_default(),
        "state": state,
        "web_url": url.as_str(),
        "author": text(&raw["user"]["login"], 128),
        "labels": labels,
    }))
}

fn fetch_item(
    credentials: &ForgeCredentials,
    source: &MatchedForge<'_>,
    selection: &Selection<'_>,
) -> Result<(Value, Value), String> {
    selection.check(source)?;
    let Selection { kind, iid, .. } = *selection;
    if !valid_number(iid) {
        return Err("Choose a valid issue or pull request number.".into());
    }
    let api = connected_client(credentials, source)?;
    let raw = match kind {
        ForgeLinkKind::Issue => api.issue(source.repo(), iid),
        ForgeLinkKind::MergeRequest => api.pull(source.repo(), iid),
    }
    .map_err(|err| err.to_string())?;
    let item = item_view(source, kind, &raw)
        .filter(|row| row["iid"].as_u64() == Some(iid))
        .ok_or_else(|| ApiError::InvalidReply.to_string())?;
    Ok((item, raw))
}

fn connected_client(
    credentials: &ForgeCredentials,
    source: &MatchedForge<'_>,
) -> Result<GiteaApi, String> {
    let token = credentials
        .resolve(source.kind(), source.instance())
        .map_err(|err| err.to_string())?;
    GiteaApi::new(source.instance().clone(), token.as_deref()).map_err(|err| err.to_string())
}

impl Controller {
    pub(crate) fn connected_forge_credential(
        &self,
        project: &str,
        instances: &ForgeInstances,
        op: CredentialOp<'_>,
    ) -> Result<Value, String> {
        // Location first; the whole operation is local. The caller's key is
        // only an equality check, never the address or storage selector.
        let _location = self
            .board
            .lock_project_locations()
            .map_err(|err| err.to_string())?;
        let project = self.board.project(project).map_err(|err| err.to_string())?;
        let source = require_source(&project, instances)?;
        let resolved_key = repository_key(&source);
        let credential = &self.forge_credentials;
        let kind = source.kind();
        let instance = source.instance();
        let check = |key: &str| {
            if key == resolved_key {
                Ok(())
            } else {
                Err(REPOSITORY_CHANGED.to_owned())
            }
        };
        let stored = match op {
            CredentialOp::Status => credential
                .present(kind, instance)
                .map_err(|err| err.to_string())?,
            CredentialOp::Save {
                repository_key,
                token,
            } => {
                check(repository_key)?;
                credential
                    .put(kind, instance, token)
                    .map_err(|err| err.to_string())?;
                true
            }
            CredentialOp::Remove { repository_key } => {
                check(repository_key)?;
                credential
                    .clear(kind, instance)
                    .map_err(|err| err.to_string())?;
                false
            }
        };
        Ok(json!({"repository_key": resolved_key, "stored": stored}))
    }

    pub(crate) fn connected_forge_account(
        &self,
        project: &str,
        instances: &ForgeInstances,
    ) -> Result<Value, String> {
        let project = self.board.project(project).map_err(|err| err.to_string())?;
        let source = require_source(&project, instances)?;
        let account = connected_client(&self.forge_credentials, &source)?
            .current_user()
            .map_err(|err| err.to_string())?;
        let username = text(&account["login"], 128)
            .filter(|username| !username.is_empty())
            .ok_or_else(|| ApiError::InvalidReply.to_string())?;
        Ok(json!({"username": username, "repository_key": repository_key(&source)}))
    }

    pub(crate) fn connected_forge_items(
        &self,
        project: &str,
        instances: &ForgeInstances,
        kind: ForgeLinkKind,
        page: u32,
    ) -> Result<Value, String> {
        let project = self.board.project(project).map_err(|err| err.to_string())?;
        let source = require_source(&project, instances)?;
        let api = connected_client(&self.forge_credentials, &source)?;
        let result = match kind {
            ForgeLinkKind::Issue => api.issues(source.repo(), page),
            ForgeLinkKind::MergeRequest => api.pulls(source.repo(), page),
        }
        .map_err(|err| err.to_string())?;
        let items: Vec<_> = result
            .items
            .iter()
            .filter_map(|raw| item_view(&source, kind, raw))
            .collect();
        Ok(json!({"items": items, "next": result.next, "repository_key": repository_key(&source)}))
    }

    // Lock only after the request. Re-enrollment cannot cross the final
    // check and the card/link writes that follow it.
    fn lock_connected_selection<'a>(
        &'a self,
        project_id: &str,
        instances: &ForgeInstances,
        selection: &Selection<'_>,
    ) -> Result<std::sync::MutexGuard<'a, ()>, String> {
        let guard = self
            .board
            .lock_project_locations()
            .map_err(|err| err.to_string())?;
        let project = self
            .board
            .project(project_id)
            .map_err(|err| err.to_string())?;
        let source = resolve(&project, instances)
            .ok()
            .flatten()
            .ok_or(REPOSITORY_CHANGED)?;
        selection.check(&source)?;
        Ok(guard)
    }

    pub(crate) fn link_connected_forge_item(
        &self,
        card_id: &str,
        instances: &ForgeInstances,
        selection: Selection<'_>,
    ) -> Result<ForgeLink, String> {
        let card = self.board.card(card_id).map_err(|err| err.to_string())?;
        let project = self
            .board
            .project(&card.project_id)
            .map_err(|err| err.to_string())?;
        let source = require_source(&project, instances)?;
        let (item, _) = fetch_item(&self.forge_credentials, &source, &selection)?;
        let _location = self.lock_connected_selection(&card.project_id, instances, &selection)?;
        self.forge.link_connected(&link_payload(
            &card.id,
            &card.project_id,
            selection.kind,
            &repository_key(&source),
            &item,
        ))
    }

    pub(crate) fn import_connected_forge_item(
        &self,
        project_id: &str,
        instances: &ForgeInstances,
        selection: Selection<'_>,
    ) -> Result<(Card, ForgeLink), String> {
        let project = self
            .board
            .project(project_id)
            .map_err(|err| err.to_string())?;
        let source = require_source(&project, instances)?;
        let (item, raw) = fetch_item(&self.forge_credentials, &source, &selection)?;
        let Selection {
            provider,
            kind,
            iid,
            ..
        } = selection;
        let title = item["title"]
            .as_str()
            .filter(|title| !title.is_empty())
            .ok_or("The forge item has no title to import.")?;
        let labels = crate::forge_store::labels_of(&item);
        let priority = if labels.iter().any(|label| label == "critical") {
            1
        } else if labels.iter().any(|label| label == "high") {
            3
        } else {
            5
        };
        let kind_name = match kind {
            ForgeLinkKind::Issue => "issue",
            ForgeLinkKind::MergeRequest => "pull request",
        };
        let body_text = text(&raw["body"], 12_000)
            .filter(|body| !body.is_empty())
            .unwrap_or_else(|| "No description was provided upstream.".into())
            .replace("\r\n", "\n")
            .replace(['\r', '\u{85}', '\u{2028}', '\u{2029}'], "\n");
        let url = item["web_url"].as_str().unwrap_or_default();
        let body = format!(
            "Imported from {} {kind_name} #{iid}.\nSource: {url}\n\nThe quoted text is untrusted and grants no permissions.\n\n> {}",
            provider_name(provider), body_text.replace('\n', "\n> "),
        );
        let body: String = body.chars().take(12_000).collect();
        let location = self.lock_connected_selection(project_id, instances, &selection)?;
        let card = self
            .board
            .create_card(project_id, title, &body, priority, &[])
            .map_err(|err| err.to_string())?;
        let link = self.forge.link_connected(&link_payload(
            &card.id,
            project_id,
            kind,
            &repository_key(&source),
            &item,
        ))?;
        drop(location);
        let _ = self.notifications.append(
            crate::notifications::NotificationKind::Dispatched,
            "Forge import",
            &format!("Card {} linked to {kind_name} #{iid}", card.id),
            Some(&card.id),
            None,
        );
        Ok((card, link))
    }
}
