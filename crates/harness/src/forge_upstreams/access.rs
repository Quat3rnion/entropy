//! Secondary reads never use a host login, primary token or caller-supplied URL.
use super::*;
use crate::forge::{connected::CredentialOp, github_client::GitHub, github_item, github_items};
use crate::forge_store::{link_payload, ForgeLink, ForgeLinkKind};
use crate::gitlab::{url_encode, GitLab, GitLabEndpoints};

#[cfg(test)]
mod tests;

enum Client {
    Github(GitHub),
    Gitlab(GitLab),
}

impl StoredUpstream {
    pub(super) fn key(&self) -> Result<String, UpstreamError> {
        let platform = Platform::parse(&self.platform)?;
        if canonical_host(&self.host)? != self.host
            || canonical_repository(&self.repository, platform)? != self.repository
        {
            return Err(UpstreamError::Invalid(
                "Invalid stored upstream identity.".into(),
            ));
        }
        Ok(repository_key(platform, &self.host, &self.repository))
    }

    fn item(&self, kind: ForgeLinkKind, number: u64) -> Item {
        Item {
            forge: if self.platform == "github" {
                ForgeKind::GitHub
            } else {
                ForgeKind::GitLab
            },
            host: self.host.clone(),
            repo: self.repository.clone(),
            kind,
            number,
        }
    }
}

impl Controller {
    pub(crate) fn secondary(
        &self,
        project: &str,
        id: &str,
    ) -> Result<StoredUpstream, UpstreamError> {
        self.board
            .project(project)
            .map_err(|_| UpstreamError::Missing("The project does not exist.".into()))?;
        self.forge
            .upstreams_for_project(project)
            .map_err(UpstreamError::Invalid)?
            .into_iter()
            .find(|r| r.id == id)
            .ok_or_else(|| UpstreamError::Missing("No such upstream for this project.".into()))
    }

    pub(crate) fn secondary_credential(
        &self,
        project: &str,
        id: &str,
        op: CredentialOp<'_>,
    ) -> Result<Value, UpstreamError> {
        let _lock = self
            .forge
            .upstream_changes
            .lock()
            .map_err(|e| UpstreamError::Invalid(e.to_string()))?;
        let row = self.secondary(project, id)?;
        let key = row.key()?;
        let binding = credential_binding(project, &key);
        match op {
            CredentialOp::Status => (),
            CredentialOp::Save {
                repository_key,
                token,
            } if repository_key == key => self
                .forge_credentials
                .put_bound(&row.platform, &binding, token)
                .map_err(|e| UpstreamError::Invalid(e.to_string()))?,
            CredentialOp::Remove { repository_key } if repository_key == key => self
                .forge_credentials
                .clear_bound(&row.platform, &binding)
                .map_err(|e| UpstreamError::Invalid(e.to_string()))?,
            _ => {
                return Err(UpstreamError::Invalid(
                    "The upstream identity does not match.".into(),
                ))
            }
        }
        self.upstream_view(project, &row)
            .map_err(UpstreamError::Invalid)
    }

    fn secondary_client(&self, row: &StoredUpstream) -> Result<Client, String> {
        let binding = credential_binding(&row.project_id, &row.key().map_err(|e| e.to_string())?);
        let token = self
            .forge_credentials
            .resolve_bound(&row.platform, &binding)
            .map_err(|e| e.to_string())?
            .ok_or("Store a token for this secondary upstream first.")?;
        if row.platform == "github" {
            GitHub::secondary_pat(&row.host, &token)
                .map(Client::Github)
                .map_err(|e| e.to_string())
        } else {
            let web = format!("https://{}", row.host);
            // Plaintext is available only to a unit-test loopback fixture.
            #[cfg(test)]
            let web = if row
                .host
                .parse::<std::net::SocketAddr>()
                .is_ok_and(|addr| addr.ip().is_loopback())
            {
                format!("http://{}", row.host)
            } else {
                web
            };
            GitLab::from_stored_pat(
                &token,
                GitLabEndpoints {
                    api: format!("{web}/api/v4"),
                    web,
                },
            )
            .map(Client::Gitlab)
            .map_err(|e| e.to_string())
        }
    }

    pub(crate) fn secondary_draft(
        &self,
        row: &StoredUpstream,
        branch: &str,
        base: &str,
        title: &str,
        body: &str,
        sha: &str,
    ) -> Result<u64, String> {
        let (pr, id, head) = match self.secondary_client(row)? {
            Client::Github(client) => {
                let body =
                    json!({"head":branch,"base":base,"title":title,"body":body,"draft":true});
                let result = client
                    .open_secondary_draft(&row.repository, &body)
                    .map_err(|_| "Secondary draft PR request failed.")?;
                (result, "number", "/head/sha")
            }
            Client::Gitlab(client) => {
                let body = json!({"source_branch":branch,"target_branch":base,"title":format!("Draft: {title}"),"description":body});
                let result = client
                    .open_secondary_draft(&row.repository, body)
                    .map_err(|_| "Secondary draft MR request failed.")?;
                (result, "iid", "/sha")
            }
        };
        if pr.pointer(head).and_then(Value::as_str) != Some(sha) {
            return Err("The forge did not confirm the approved draft head.".into());
        }
        pr[id]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| "Missing draft change number.".into())
    }

    /// The secondary repository's own default branch, resolved from the forge.
    /// This is the only authoritative base for a secondary draft; the enrolled
    /// checkout branch belongs to the primary and must not be reused. Ref
    /// validity, including slash-separated names, is the caller's
    /// check-ref-format concern.
    pub(crate) fn secondary_default_branch(&self, row: &StoredUpstream) -> Result<String, String> {
        let value = match self.secondary_client(row)? {
            Client::Github(client) => client
                .feed_api(&format!("repos/{}", row.repository))
                .map_err(|error| error.to_string())?,
            Client::Gitlab(client) => client
                .forge_json(&format!("projects/{}", url_encode(&row.repository)))
                .map_err(|error| error.to_string())?,
        };
        value["default_branch"]
            .as_str()
            .filter(|branch| !branch.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "The secondary repository has no usable default branch.".to_string())
    }

    /// Recover the number of an unconfirmed secondary draft by exact match on
    /// repository identity, source branch, base and head. Only an unambiguous
    /// single open draft inside the same repository is returned; a truncated
    /// list, a fork, missing identity or any ambiguity is rejected. A lost
    /// response is never replayed.
    pub(crate) fn secondary_find_draft(
        &self,
        row: &StoredUpstream,
        branch: &str,
        base: &str,
        sha: &str,
    ) -> Result<Option<u64>, String> {
        let mut found = Vec::new();
        let truncated = match self.secondary_client(row)? {
            Client::Github(client) => {
                let owner = row.repository.split('/').next().unwrap_or_default();
                let head = encode_query_value(&format!("{owner}:{branch}"));
                let (value, next) = client
                    .feed_page(&format!(
                        "repos/{}/pulls?head={head}&state=open&per_page=100",
                        row.repository
                    ))
                    .map_err(|error| error.to_string())?;
                for pr in value
                    .as_array()
                    .ok_or_else(|| "Invalid GitHub pull list.".to_string())?
                {
                    if pr["state"].as_str() != Some("open")
                        || pr["draft"].as_bool() != Some(true)
                        || pr["head"]["ref"].as_str() != Some(branch)
                        || pr["head"]["sha"].as_str() != Some(sha)
                        || pr["base"]["ref"].as_str() != Some(base)
                        || !pr["head"]["repo"]["full_name"]
                            .as_str()
                            .is_some_and(|name| name.eq_ignore_ascii_case(&row.repository))
                        || !pr["base"]["repo"]["full_name"]
                            .as_str()
                            .is_some_and(|name| name.eq_ignore_ascii_case(&row.repository))
                    {
                        continue;
                    }
                    if let Some(number) = pr["number"].as_u64().filter(|n| *n > 0) {
                        found.push(number);
                    }
                }
                next.is_some()
            }
            Client::Gitlab(client) => {
                let (items, next) = client
                    .forge_page(
                        &format!(
                            "projects/{}/merge_requests?source_branch={}&state=opened",
                            url_encode(&row.repository),
                            encode_query_value(branch)
                        ),
                        1,
                        100,
                    )
                    .map_err(|error| error.to_string())?;
                for mr in &items {
                    if mr["state"].as_str() != Some("opened")
                        || (mr["draft"].as_bool() != Some(true)
                            && mr["work_in_progress"].as_bool() != Some(true))
                        || mr["source_branch"].as_str() != Some(branch)
                        || mr["sha"].as_str() != Some(sha)
                        || mr["target_branch"].as_str() != Some(base)
                    {
                        continue;
                    }
                    // The endpoint scopes the target to this repository; equal
                    // project IDs prove the source is the same repository and
                    // reject forks and missing identity.
                    match (
                        mr["source_project_id"].as_u64(),
                        mr["target_project_id"].as_u64(),
                    ) {
                        (Some(source), Some(target)) if source == target => {}
                        _ => continue,
                    }
                    if let Some(iid) = mr["iid"].as_u64().filter(|n| *n > 0) {
                        found.push(iid);
                    }
                }
                next.is_some()
            }
        };
        Ok(if truncated {
            None
        } else {
            match found.as_slice() {
                [only] => Some(*only),
                _ => None,
            }
        })
    }

    pub(crate) fn secondary_link_target(
        &self,
        link: &ForgeLink,
    ) -> Result<Option<(StoredUpstream, Item)>, String> {
        for row in self.forge.upstreams_for_project(&link.project_id)? {
            if row.key().map_err(|e| e.to_string())? == link.gitlab_project {
                let item = row.item(link.kind, link.iid);
                if item.url() == link.web_url {
                    return Ok(Some((row, item)));
                }
            }
        }
        Ok(None)
    }

    pub(crate) fn secondary_reader(
        &self,
        row: &StoredUpstream,
    ) -> Result<std::sync::Arc<dyn crate::forge::FeedForge>, crate::forge::ForgeError> {
        Ok(
            match self
                .secondary_client(row)
                .map_err(crate::forge::ForgeError::Read)?
            {
                Client::Github(c) => std::sync::Arc::new(c),
                Client::Gitlab(c) => std::sync::Arc::new(c),
            },
        )
    }

    pub(crate) fn secondary_items(
        &self,
        project: &str,
        id: &str,
        kind: ForgeLinkKind,
        page: u64,
    ) -> Result<Value, UpstreamError> {
        let row = self.secondary(project, id)?;
        let item = row.item(kind, 0);
        let client = self
            .secondary_client(&row)
            .map_err(UpstreamError::Invalid)?;
        client.page(&item, page).map_err(UpstreamError::Invalid)
    }

    pub(crate) fn link_secondary(
        &self,
        card: &str,
        id: &str,
        key: &str,
        kind: ForgeLinkKind,
        iid: u64,
    ) -> Result<ForgeLink, String> {
        if iid == 0 || iid > 9_007_199_254_740_991 {
            return Err("Choose a valid item number.".into());
        }
        let card = self.board.card(card).map_err(|e| e.to_string())?;
        let row = self
            .secondary(&card.project_id, id)
            .map_err(|e| e.to_string())?;
        if key != row.key().map_err(|e| e.to_string())? {
            return Err("The upstream identity does not match.".into());
        }
        let item = row.item(kind, iid);
        let data = self.secondary_client(&row)?.one(&item)?;
        self.forge
            .link_secondary_item(&link_payload(&card.id, &card.project_id, kind, key, &data))
    }
}

impl Client {
    fn page(&self, item: &Item, page: u64) -> Result<Value, String> {
        let project = url_encode(&item.repo);
        let (rows, next) = match self {
            Self::Github(client) => {
                return github_items(client, item, page).map_err(|e| e.to_string())
            }
            Self::Gitlab(client) => match item.kind {
                ForgeLinkKind::Issue => client
                    .issues(&project, "all", None, page)
                    .map(|(r, n)| (json!(r), n)),
                ForgeLinkKind::MergeRequest => client
                    .merge_requests(&project, "all", page)
                    .map(|(r, n)| (json!(r), n)),
            }
            .map_err(|e| e.to_string())?,
        };
        let mut records = Vec::new();
        for row in rows.as_array().ok_or("Invalid upstream page.")? {
            let number = row["iid"]
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or("Invalid upstream item number.")?;
            records.push(checked_gitlab_row(
                &Item {
                    number,
                    ..item.clone()
                },
                row,
            )?);
        }
        Ok(json!({"items":records,"next":next}))
    }

    fn one(&self, item: &Item) -> Result<Value, String> {
        let project = url_encode(&item.repo);
        let row = match self {
            Self::Github(client) => return github_item(client, item).map_err(|e| e.to_string()),
            Self::Gitlab(client) => match item.kind {
                ForgeLinkKind::Issue => client.issue(&project, item.number).map(|r| json!(r)),
                ForgeLinkKind::MergeRequest => client
                    .merge_request(&project, item.number)
                    .map(|r| json!(r)),
            }
            .map_err(|e| e.to_string())?,
        };
        checked_gitlab_row(item, &row)
    }
}

/// Percent-encode a query value so branch, owner and project names cannot
/// inject delimiters or extra path segments into the request.
fn encode_query_value(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn checked_gitlab_row(item: &Item, row: &Value) -> Result<Value, String> {
    let url = item.url();
    if row["iid"] != item.number
        || !row["web_url"]
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case(&url))
    {
        return Err("The item did not match the selected upstream.".into());
    }
    Ok(
        json!({"iid":item.number,"web_url":url,"title":row["title"],"state":row["state"],"author":row["author"]}),
    )
}
