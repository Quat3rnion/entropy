//! GitLab REST integration: issues, merge requests, branches and comments.
//!
//! The base URL defaults to git.lumina.software, so a self-hosted instance
//! works without configuration. A token comes from the controller environment
//! by declared variable name and is never stored, logged or returned. Every
//! request is bounded, and Git operations run with argument vectors, never a
//! shell.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_PER_PAGE: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabEndpoints {
    pub api: String,
    pub web: String,
}

impl Default for GitLabEndpoints {
    fn default() -> Self {
        Self {
            api: "https://git.lumina.software/api/v4".to_string(),
            web: "https://git.lumina.software".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitLabIssue {
    pub iid: u64,
    pub title: String,
    pub description: String,
    pub state: String,
    pub labels: Vec<String>,
    pub author: String,
    pub assignees: Vec<String>,
    pub web_url: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub milestone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitLabMergeRequest {
    pub iid: u64,
    pub title: String,
    pub description: String,
    pub state: String,
    pub source_branch: String,
    pub target_branch: String,
    pub draft: bool,
    pub merged: bool,
    pub labels: Vec<String>,
    pub author: String,
    pub web_url: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub merge_status: String,
    pub has_conflicts: bool,
    pub pipeline_status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitLabBranch {
    pub name: String,
    pub default: bool,
    pub merged: bool,
    pub protected: bool,
    pub last_commit: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitLabComment {
    pub id: u64,
    pub author: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitLabIdentity {
    pub username: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgeApiError {
    NoToken(String),
    Unauthorized,
    NotFound(String),
    Http(u16, String),
    Network(String),
    Decode(String),
}

impl std::fmt::Display for ForgeApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoToken(var) => write!(f, "no token: set {var} on the controller host"),
            Self::Unauthorized => write!(f, "the token was refused (401); check its scope"),
            Self::NotFound(what) => write!(f, "not found: {what}"),
            Self::Http(status, body) => write!(f, "GitLab returned HTTP {status}: {body}"),
            Self::Network(msg) => write!(f, "GitLab request failed: {msg}"),
            Self::Decode(msg) => write!(f, "GitLab response could not be read: {msg}"),
        }
    }
}
impl std::error::Error for ForgeApiError {}

fn client() -> Result<reqwest::blocking::Client, ForgeApiError> {
    reqwest::blocking::Client::builder()
        .timeout(TIMEOUT)
        .user_agent("entropy-harness")
        .build()
        .map_err(|e| ForgeApiError::Network(e.to_string()))
}

fn string_at(value: &Value, pointer: &str) -> String {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn time_at(value: &Value, pointer: &str) -> Option<DateTime<Utc>> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .and_then(|raw| raw.parse().ok())
}

fn parse_issue(item: &Value) -> GitLabIssue {
    GitLabIssue {
        iid: item["iid"].as_u64().unwrap_or(0),
        title: string_at(item, "/title"),
        description: string_at(item, "/description"),
        state: string_at(item, "/state"),
        labels: item["labels"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        author: string_at(item, "/author/username"),
        assignees: item["assignees"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|person| person["username"].as_str())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        web_url: string_at(item, "/web_url"),
        created_at: time_at(item, "/created_at").unwrap_or_else(Utc::now),
        updated_at: time_at(item, "/updated_at").unwrap_or_else(Utc::now),
        milestone: item["milestone"]["title"].as_str().map(str::to_string),
    }
}

fn parse_merge_request(item: &Value) -> GitLabMergeRequest {
    GitLabMergeRequest {
        iid: item["iid"].as_u64().unwrap_or(0),
        title: string_at(item, "/title"),
        description: string_at(item, "/description"),
        state: string_at(item, "/state"),
        source_branch: string_at(item, "/source_branch"),
        target_branch: string_at(item, "/target_branch"),
        draft: item["draft"].as_bool().unwrap_or(false),
        merged: item["state"].as_str() == Some("merged"),
        labels: item["labels"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        author: string_at(item, "/author/username"),
        web_url: string_at(item, "/web_url"),
        created_at: time_at(item, "/created_at").unwrap_or_else(Utc::now),
        updated_at: time_at(item, "/updated_at").unwrap_or_else(Utc::now),
        merge_status: string_at(item, "/merge_status"),
        has_conflicts: item["has_conflicts"].as_bool().unwrap_or(false),
        pipeline_status: item["head_pipeline"]["status"].as_str().map(str::to_string),
    }
}

fn parse_branch(item: &Value) -> GitLabBranch {
    GitLabBranch {
        name: string_at(item, "/name"),
        default: item["default"].as_bool().unwrap_or(false),
        merged: item["merged"].as_bool().unwrap_or(false),
        protected: item["protected"].as_bool().unwrap_or(false),
        last_commit: string_at(item, "/commit/id"),
    }
}

/// One project's GitLab world. `project_id` is the GitLab numeric id or
/// URL-encoded path; the caller supplies it from a loaded list.
pub struct GitLab {
    endpoints: GitLabEndpoints,
    token: String,
}

impl GitLab {
    /// Read the token from the controller host environment. `var` names the
    /// variable; the value never leaves this module except in Authorization
    /// headers.
    /// Endpoints default to the production GitLab, overridable with
    /// `ENTROPY_GITLAB_API` and `ENTROPY_GITLAB_WEB` for tests and mirrors.
    pub fn endpoints_from_env() -> GitLabEndpoints {
        let mut endpoints = GitLabEndpoints::default();
        if let Ok(api) = std::env::var("ENTROPY_GITLAB_API") {
            let api = api.trim().trim_end_matches('/').to_string();
            if !api.is_empty() {
                endpoints.api = api;
            }
        }
        if let Ok(web) = std::env::var("ENTROPY_GITLAB_WEB") {
            let web = web.trim().trim_end_matches('/').to_string();
            if !web.is_empty() {
                endpoints.web = web;
            }
        }
        endpoints
    }

    pub fn from_env(var: &str, endpoints: GitLabEndpoints) -> Result<Self, ForgeApiError> {
        let token = std::env::var(var)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| ForgeApiError::NoToken(var.to_string()))?;
        Self::from_env_with(&token, endpoints)
    }

    /// Build a client from an explicit token. Only for tests and callers that
    /// already hold a secret; the controller path is `from_env`.
    pub fn from_env_with(token: &str, endpoints: GitLabEndpoints) -> Result<Self, ForgeApiError> {
        let token = token.trim().to_string();
        if token.is_empty() {
            return Err(ForgeApiError::NoToken("empty token".to_string()));
        }
        Ok(Self { endpoints, token })
    }

    fn get(&self, path: &str, query: &str) -> Result<Value, ForgeApiError> {
        let url = format!(
            "{}/{}{}{}",
            self.endpoints.api.trim_end_matches('/'),
            path.trim_start_matches('/'),
            if query.is_empty() { "" } else { "?" },
            query
        );
        let response = client()?
            .get(&url)
            .header("PRIVATE-TOKEN", &self.token)
            .send()
            .map_err(|e| ForgeApiError::Network(e.to_string()))?;
        let status = response.status().as_u16();
        let body = response
            .text()
            .map_err(|e| ForgeApiError::Decode(e.to_string()))?;
        match status {
            200..=299 => {
                serde_json::from_str(&body).map_err(|e| ForgeApiError::Decode(e.to_string()))
            }
            401 => Err(ForgeApiError::Unauthorized),
            403 => Err(ForgeApiError::Http(403, "forbidden".to_string())),
            404 => Err(ForgeApiError::NotFound(path.to_string())),
            429 => Err(ForgeApiError::Http(429, "rate limited".to_string())),
            _ => Err(ForgeApiError::Http(
                status,
                crate::traces::TraceStore::redact(&body)
                    .chars()
                    .take(300)
                    .collect(),
            )),
        }
    }

    // Forge reads bind the token to the enrolled host and never redirect it.
    pub(crate) fn forge_read(
        &self,
        path: &str,
    ) -> Result<reqwest::blocking::Response, crate::forge::ForgeError> {
        use crate::forge::ForgeError;
        let client = reqwest::blocking::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("entropy-harness")
            .build()
            .map_err(|error| ForgeError::Read(error.to_string()))?;
        let response = client
            .get(format!(
                "{}/{path}",
                self.endpoints.api.trim_end_matches('/')
            ))
            .header("PRIVATE-TOKEN", &self.token)
            .send()
            .map_err(|error| ForgeError::Read(error.to_string()))?;
        if response.status().as_u16() == 429 {
            return Err(ForgeError::RateLimited(
                response
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(crate::forge_cli::retry_delay)
                    .unwrap_or(std::time::Duration::from_secs(60)),
            ));
        }
        if response.status().is_redirection() {
            return Err(ForgeError::Read("Forge request redirected".into()));
        }
        response
            .error_for_status()
            .map_err(|error| ForgeError::Read(error.to_string()))
    }

    pub fn status(
        &self,
        project: &str,
        pr: u64,
    ) -> Result<crate::forge::ChangeStatus, crate::forge::ForgeError> {
        use crate::forge::ForgeError;
        let path = format!("projects/{}", url_encode(project));
        let mr: Value = self
            .forge_read(&format!("{path}/merge_requests/{pr}"))?
            .json()
            .map_err(|error| ForgeError::Read(error.to_string()))?;
        let mut jobs = Vec::new();
        if let Some(id) = mr["head_pipeline"]["id"].as_u64() {
            let mut page = Some(1u32);
            while let Some(index) = page {
                let response = self.forge_read(&format!(
                    "{path}/pipelines/{id}/jobs?per_page=100&page={index}"
                ))?;
                page = response
                    .headers()
                    .get("x-next-page")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u32>().ok())
                    .filter(|next| *next > index);
                jobs.extend(
                    response
                        .json::<Vec<Value>>()
                        .map_err(|error| ForgeError::Read(error.to_string()))?,
                );
            }
        }
        crate::forge_cli::gitlab_status(&mr, &Value::Array(jobs))
    }

    pub fn failed_log(
        &self,
        project: &str,
        check: &crate::forge::Check,
    ) -> Result<Option<String>, crate::forge::ForgeError> {
        let Some(id) = crate::forge_cli::gitlab_job_id(check) else {
            return Ok(None);
        };
        let response =
            self.forge_read(&format!("projects/{}/jobs/{id}/trace", url_encode(project)))?;
        crate::forge_cli::read_tail(response, 4096)
            .map(Some)
            .map_err(crate::forge_cli::read_error)
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        json_body: Value,
    ) -> Result<Value, ForgeApiError> {
        let url = format!(
            "{}/{}",
            self.endpoints.api.trim_end_matches('/'),
            path.trim_start_matches('/')
        );
        let response = client()?
            .request(method, &url)
            .header("PRIVATE-TOKEN", &self.token)
            .json(&json_body)
            .send()
            .map_err(|e| ForgeApiError::Network(e.to_string()))?;
        let status = response.status().as_u16();
        let body = response
            .text()
            .map_err(|e| ForgeApiError::Decode(e.to_string()))?;
        match status {
            200..=299 => {
                serde_json::from_str(&body).map_err(|e| ForgeApiError::Decode(e.to_string()))
            }
            401 => Err(ForgeApiError::Unauthorized),
            404 => Err(ForgeApiError::NotFound(path.to_string())),
            _ => Err(ForgeApiError::Http(
                status,
                crate::traces::TraceStore::redact(&body)
                    .chars()
                    .take(300)
                    .collect(),
            )),
        }
    }

    fn list_page(
        &self,
        path: &str,
        query: &str,
        page: u64,
    ) -> Result<(Vec<Value>, Option<u64>), ForgeApiError> {
        let separator = if query.is_empty() { "" } else { "&" };
        let value = self.get(
            path,
            &format!("{query}{separator}per_page={MAX_PER_PAGE}&page={page}"),
        )?;
        let items = value.as_array().cloned().unwrap_or_default();
        let next = items.len() == MAX_PER_PAGE;
        Ok((items, if next { Some(page + 1) } else { None }))
    }

    /// Who the token belongs to. The natural first call to check a token.
    pub fn whoami(&self) -> Result<GitLabIdentity, ForgeApiError> {
        let value = self.get("user", "")?;
        Ok(GitLabIdentity {
            username: string_at(&value, "/username"),
            name: string_at(&value, "/name"),
        })
    }

    /// Projects the token can see, newest activity first.
    pub fn projects(
        &self,
        search: Option<&str>,
        page: u64,
    ) -> Result<(Vec<Value>, Option<u64>), ForgeApiError> {
        let query = match search.filter(|value| !value.trim().is_empty()) {
            Some(search) => format!("search={}", url_encode(search)),
            None => String::new(),
        };
        let (items, next) = self.list_page("projects", &query, page.max(1))?;
        Ok((items, next))
    }

    pub fn issues(
        &self,
        project_id: &str,
        state: &str,
        labels: Option<&str>,
        page: u64,
    ) -> Result<(Vec<GitLabIssue>, Option<u64>), ForgeApiError> {
        let mut query = format!("state={}", state_encode(state));
        if let Some(labels) = labels.filter(|value| !value.trim().is_empty()) {
            query.push_str(&format!("&labels={}", url_encode(labels)));
        }
        query.push_str("&order_by=updated_at");
        let (items, next) = self.list_page(
            &format!("projects/{project_id}/issues"),
            &query,
            page.max(1),
        )?;
        Ok((items.iter().map(parse_issue).collect(), next))
    }

    /// Issues and merge requests are different endpoints; this one includes
    /// open and closed requests with conflict and pipeline state.
    pub fn merge_requests(
        &self,
        project_id: &str,
        state: &str,
        page: u64,
    ) -> Result<(Vec<GitLabMergeRequest>, Option<u64>), ForgeApiError> {
        let query = format!("state={}&order_by=updated_at", state_encode(state));
        let (items, next) = self.list_page(
            &format!("projects/{project_id}/merge_requests"),
            &query,
            page.max(1),
        )?;
        Ok((items.iter().map(parse_merge_request).collect(), next))
    }

    pub fn merge_request(
        &self,
        project_id: &str,
        iid: u64,
    ) -> Result<GitLabMergeRequest, ForgeApiError> {
        Ok(parse_merge_request(&self.get(
            &format!("projects/{project_id}/merge_requests/{iid}"),
            "",
        )?))
    }

    pub fn issue(&self, project_id: &str, iid: u64) -> Result<GitLabIssue, ForgeApiError> {
        Ok(parse_issue(
            &self.get(&format!("projects/{project_id}/issues/{iid}"), "")?,
        ))
    }

    /// Discussion notes on an issue or merge request, oldest first.
    pub fn comments(
        &self,
        project_id: &str,
        kind: ForgeItem,
        iid: u64,
        page: u64,
    ) -> Result<(Vec<GitLabComment>, Option<u64>), ForgeApiError> {
        let path = format!("projects/{project_id}/{}/{}/notes", kind.path(), iid);
        let (items, next) = self.list_page(&path, "", page.max(1))?;
        let comments = items
            .iter()
            .filter(|item| item["system"].as_bool() != Some(true))
            .map(|item| GitLabComment {
                id: item["id"].as_u64().unwrap_or(0),
                author: string_at(item, "/author/username"),
                body: string_at(item, "/body"),
                created_at: time_at(item, "/created_at").unwrap_or_else(Utc::now),
            })
            .collect();
        Ok((comments, next))
    }

    pub fn branches(
        &self,
        project_id: &str,
        page: u64,
    ) -> Result<(Vec<GitLabBranch>, Option<u64>), ForgeApiError> {
        let (items, next) = self.list_page(
            &format!("projects/{project_id}/repository/branches"),
            "",
            page.max(1),
        )?;
        Ok((items.iter().map(parse_branch).collect(), next))
    }

    /// Comment on an issue or merge request as the token's identity. The body
    /// is plain Markdown sent as given.
    pub fn comment(
        &self,
        project_id: &str,
        kind: ForgeItem,
        iid: u64,
        body: &str,
    ) -> Result<GitLabComment, ForgeApiError> {
        if body.trim().is_empty() {
            return Err(ForgeApiError::Http(400, "comment body is empty".to_string()).into());
        }
        let value = self.request(
            reqwest::Method::POST,
            &format!("projects/{project_id}/{}/{}/notes", kind.path(), iid),
            json!({"body": body.chars().take(10_000).collect::<String>()}),
        )?;
        Ok(GitLabComment {
            id: value["id"].as_u64().unwrap_or(0),
            author: string_at(&value, "/author/username"),
            body: string_at(&value, "/body"),
            created_at: time_at(&value, "/created_at").unwrap_or_else(Utc::now),
        })
    }

    /// Update labels and state on an issue. Only fields that are present are
    /// sent, so a caller can change one thing.
    pub fn update_issue(
        &self,
        project_id: &str,
        iid: u64,
        state_event: Option<&str>,
        add_labels: Option<&str>,
        remove_labels: Option<&str>,
    ) -> Result<GitLabIssue, ForgeApiError> {
        let mut body = json!({});
        if let Some(state) = state_event.filter(|value| matches!(*value, "close" | "reopen")) {
            body["state_event"] = json!(state);
        }
        if let Some(add) = add_labels.filter(|value| !value.trim().is_empty()) {
            body["add_labels"] = json!(add);
        }
        if let Some(remove) = remove_labels.filter(|value| !value.trim().is_empty()) {
            body["remove_labels"] = json!(remove);
        }
        if body.as_object().is_some_and(|map| map.is_empty()) {
            return Err(ForgeApiError::Http(400, "nothing to update".to_string()).into());
        }
        Ok(parse_issue(&self.request(
            reqwest::Method::PUT,
            &format!("projects/{project_id}/issues/{iid}"),
            body,
        )?))
    }

    /// Accept a merge request. `merge_when_pipeline_succeeds` is not set, so a
    /// failing pipeline refuses the merge server-side.
    pub fn merge(&self, project_id: &str, iid: u64) -> Result<GitLabMergeRequest, ForgeApiError> {
        Ok(parse_merge_request(&self.request(
            reqwest::Method::PUT,
            &format!("projects/{project_id}/merge_requests/{iid}/merge"),
            json!({"should_remove_source_branch": false}),
        )?))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForgeItem {
    Issue,
    MergeRequest,
}

impl ForgeItem {
    fn path(self) -> &'static str {
        match self {
            Self::Issue => "issues",
            Self::MergeRequest => "merge_requests",
        }
    }
}

fn state_encode(state: &str) -> String {
    match state {
        "opened" | "closed" | "merged" | "all" => state.to_string(),
        _ => "all".to_string(),
    }
}

pub(crate) fn url_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.trim().bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// GitLab URL forms accepted for project enrollment: web URLs and SSH URLs.
/// Returns (host, project_path, ssh_url).
pub fn parse_gitlab_url(url: &str) -> Result<(String, String, String), ForgeApiError> {
    let url = url.trim().trim_end_matches('/');
    let (host, path) = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .or_else(|| url.strip_prefix("ssh://"))
    {
        let (host, path) = rest
            .split_once('/')
            .ok_or_else(|| ForgeApiError::NotFound("project path after the host".to_string()))?;
        (host.to_string(), path.to_string())
    } else if let Some((user, path)) = url.split_once(':') {
        if user.contains('@') {
            (
                user.trim_start_matches("git@").to_string(),
                path.to_string(),
            )
        } else {
            return Err(ForgeApiError::NotFound(
                "expected https://host/group/project or git@host:group/project".to_string(),
            ));
        }
    } else {
        return Err(ForgeApiError::NotFound(
            "expected https://host/group/project or git@host:group/project".to_string(),
        ));
    };
    let path = path.trim_end_matches(".git").to_string();
    if path.is_empty() || path.split('/').count() < 2 {
        return Err(ForgeApiError::NotFound(
            "a GitLab project path needs group/project".to_string(),
        ));
    }
    if path
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '$' | '`' | '\'' | '"' | '\\'))
    {
        return Err(ForgeApiError::NotFound(
            "the project path contains forbidden characters".to_string(),
        ));
    }
    Ok((host.clone(), path.clone(), format!("git@{host}:{path}.git")))
}

/// Which GitLab project a checkout belongs to, from its origin remote. Git is
/// invoked with an argument vector in the project directory.
pub fn origin_of(directory: &std::path::Path) -> Option<(String, String)> {
    let out = crate::execution::controller_git()
        .args(["remote", "get-url", "origin"])
        .current_dir(directory)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    parse_gitlab_url(&url)
        .ok()
        .map(|(host, path, _)| (host, path))
}

/// Worktree status for the linked forge: branch, dirty files, ahead and behind
/// counts against upstream. Git runs with argument vectors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorktreeStatus {
    pub branch: String,
    pub upstream: Option<String>,
    pub ahead: u64,
    pub behind: u64,
    pub dirty_files: u64,
    pub head: String,
}

pub fn worktree_status(directory: &std::path::Path) -> Result<WorktreeStatus, String> {
    let run = |args: &[&str]| -> Result<String, String> {
        let out = crate::execution::controller_git()
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
            ])
            .args(args)
            .current_dir(directory)
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let branch_line = run(&["status", "-b", "--porcelain"]).unwrap_or_default();
    let header = branch_line
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("## "))
        .unwrap_or("")
        .to_string();
    let mut branch = header.clone();
    let mut upstream = None;
    let (mut ahead, mut behind) = (0u64, 0u64);
    if let Some((name, rest)) = header.split_once("...") {
        branch = name.to_string();
        let tracking = rest.split(' ').next().unwrap_or("");
        if !tracking.is_empty() && tracking != "[gone]" {
            upstream = Some(tracking.to_string());
        }
        if let Some(part) = rest.split('[').nth(1) {
            for token in part.trim_end_matches(']').split(',') {
                let token = token.trim();
                if let Some(count) = token.strip_prefix("ahead ") {
                    ahead = count.parse().unwrap_or(0);
                } else if let Some(count) = token.strip_prefix("behind ") {
                    behind = count.parse().unwrap_or(0);
                }
            }
        }
    }
    let dirty = run(&["status", "--porcelain"])
        .map(|text| text.lines().count() as u64)
        .unwrap_or(0);
    let head = run(&["rev-parse", "--short", "HEAD"]).unwrap_or_default();
    Ok(WorktreeStatus {
        branch,
        upstream,
        ahead,
        behind,
        dirty_files: dirty,
        head,
    })
}

/// One row of `git log --pretty` for a project: recent local history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommitRow {
    pub sha: String,
    pub author: String,
    pub at: String,
    pub subject: String,
}

pub fn recent_commits(directory: &std::path::Path, limit: usize) -> Result<Vec<CommitRow>, String> {
    let out = crate::execution::controller_git()
        .args([
            "log",
            &format!("-{limit}"),
            "--pretty=format:%h%x09%an%x09%ad%x09%s",
            "--date=short",
        ])
        .current_dir(directory)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let mut parts = line.splitn(4, '\t');
            CommitRow {
                sha: parts.next().unwrap_or("").to_string(),
                author: parts.next().unwrap_or("").to_string(),
                at: parts.next().unwrap_or("").to_string(),
                subject: parts.next().unwrap_or("").to_string(),
            }
        })
        .collect())
}

/// Files changed relative to a base revision, with their diffs, for a change
/// payload. Reads only; nothing is staged or committed here.
pub fn diff_against(
    directory: &std::path::Path,
    base: &str,
) -> Result<BTreeMap<String, String>, String> {
    let out = crate::execution::controller_git()
        .args([
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--name-only",
            base,
        ])
        .current_dir(directory)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let mut files = BTreeMap::new();
    for name in String::from_utf8_lossy(&out.stdout).lines() {
        if name.trim().is_empty() {
            continue;
        }
        let patch = crate::execution::controller_git()
            .args(["diff", "--no-ext-diff", "--no-textconv", base, "--", name])
            .current_dir(directory)
            .output()
            .map_err(|e| e.to_string())?;
        files.insert(
            name.to_string(),
            String::from_utf8_lossy(&patch.stdout).to_string(),
        );
    }
    Ok(files)
}

/// The web host of a project path setting, when one was recorded with a URL.
/// None falls back to the caller's default.
pub fn host_of(project: Option<&str>) -> Option<String> {
    project
        .and_then(|project| {
            ["https://", "http://"]
                .iter()
                .find_map(|prefix| project.strip_prefix(prefix))
        })
        .and_then(|rest| rest.split('/').next().map(str::to_string))
}
