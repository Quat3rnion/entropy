//! GitLab integration: issues, merge requests, branches and comments.
//!
//! Reads can use a stored PAT, a host's glab sign-in, or a legacy environment
//! token. Remote credentials must not appear in command arguments or errors
//! on the explicit credential paths.

use crate::forge::ForgeError;
use chrono::{DateTime, Utc};
use reqwest::blocking::Response;
use reqwest::header::HeaderValue;
use reqwest::{Method, Url};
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

fn client(
    no_redirect: bool,
    scoped: bool,
    write: bool,
) -> Result<reqwest::blocking::Client, ForgeApiError> {
    let mut builder = reqwest::blocking::Client::builder()
        .timeout(TIMEOUT)
        .user_agent("entropy-harness");
    if no_redirect {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    }
    if scoped && write {
        builder = builder.no_proxy().retry(reqwest::retry::never());
    }
    builder
        .build()
        .map_err(|error| network_error(scoped, error))
}

fn network_error(scoped: bool, error: impl std::fmt::Display) -> ForgeApiError {
    ForgeApiError::Network(if scoped {
        "connection failed".into()
    } else {
        error.to_string()
    })
}

fn decode_error(scoped: bool, error: impl std::fmt::Display) -> ForgeApiError {
    ForgeApiError::Decode(if scoped {
        "invalid response".into()
    } else {
        error.to_string()
    })
}

fn response_error(status: u16) -> ForgeApiError {
    match status {
        401 => ForgeApiError::Unauthorized,
        404 => ForgeApiError::NotFound("GitLab resource".into()),
        _ => ForgeApiError::Http(
            status,
            match status {
                300..=399 => "redirect refused",
                403 => "forbidden",
                429 => "rate limited",
                _ => "request failed",
            }
            .into(),
        ),
    }
}

fn forge_error(error: ForgeApiError) -> ForgeError {
    match error {
        ForgeApiError::Http(429, _) => ForgeError::RateLimited(Duration::from_secs(60)),
        _ => ForgeError::Read(error.to_string()),
    }
}

enum WireResponse {
    Rest(Response),
    Glab {
        status: u16,
        headers: BTreeMap<String, String>,
        body: String,
    },
}

impl WireResponse {
    fn from_glab(output: String) -> Result<Self, ForgeApiError> {
        let status = crate::forge_cli::glab_http_status(&output)
            .filter(|code| (100..=599).contains(code))
            .ok_or_else(|| decode_error(true, ""))?;
        let (head, body) = ["\r\n\r\n", "\n\n", "\n\r\n"]
            .into_iter()
            .filter_map(|separator| output.split_once(separator))
            .min_by_key(|(head, _)| head.len())
            .ok_or_else(|| decode_error(true, ""))?;
        let headers = head
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_string()))
            .collect();
        Ok(Self::Glab {
            status,
            headers,
            body: body.to_string(),
        })
    }

    fn status(&self) -> u16 {
        match self {
            Self::Rest(response) => response.status().as_u16(),
            Self::Glab { status, .. } => *status,
        }
    }

    fn header(&self, name: &str) -> Option<&str> {
        match self {
            Self::Rest(response) => response.headers().get(name)?.to_str().ok(),
            Self::Glab { headers, .. } => headers.get(name).map(String::as_str),
        }
    }

    fn value(self, scoped: bool) -> Result<Value, ForgeApiError> {
        let value: Value = match self {
            Self::Rest(response) => response.json().map_err(|error| decode_error(scoped, error)),
            Self::Glab { body, .. } => {
                serde_json::from_str(&body).map_err(|error| decode_error(scoped, error))
            }
        }?;
        if scoped && value.is_object() {
            // Some glab versions return a successful exit for a GitLab error
            // envelope. Never parse one as an empty/missing GitLab record.
            if let Some(message) = value.get("message").and_then(Value::as_str) {
                let code = message
                    .split_ascii_whitespace()
                    .next()
                    .and_then(|text| text.parse::<u16>().ok())
                    .filter(|code| (400..=599).contains(code));
                return Err(code.map_or_else(|| decode_error(true, ""), response_error));
            }
            if value.get("message").is_some() || value.get("error").is_some() {
                return Err(decode_error(true, ""));
            }
        }
        Ok(value)
    }

    /// `Some(None)` is an explicit final page; `None` means no metadata.
    fn next_page(&self, page: u64) -> Option<Option<u64>> {
        if let Some(next) = self.header("x-next-page") {
            return Some(next.trim().parse::<u64>().ok().filter(|next| *next > page));
        }
        let link = self.header("link")?;
        let next = link.split(',').find_map(|link| {
            let (url, attributes) = link.trim().strip_prefix('<')?.split_once('>')?;
            if !attributes
                .split(';')
                .any(|part| part.trim() == "rel=\"next\"")
            {
                return None;
            }
            // Use only the page number. Never send credentials to a URL
            // from a pagination or redirect header.
            url.split_once('?')?
                .1
                .split('&')
                .find_map(|part| part.strip_prefix("page=")?.parse::<u64>().ok())
        });
        Some(next.filter(|next| *next > page))
    }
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

enum Transport {
    Rest {
        api: String,
        token: HeaderValue,
        scoped: bool,
    },
    Glab {
        host: String,
    },
}

fn safe_endpoint(endpoint: &str) -> bool {
    if endpoint.starts_with(['/', '-']) || endpoint.is_empty() {
        return false;
    }
    let bytes = endpoint.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'%' {
            if !bytes
                .get(index + 1..index + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
            {
                return false;
            }
        } else if !byte.is_ascii_alphanumeric() && !b"-._~/=?&".contains(byte) {
            return false;
        }
    }
    let path = endpoint.split('?').next().unwrap_or_default();
    percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .is_ok_and(|decoded| {
            !decoded.split('/').any(|segment| {
                matches!(segment, "" | "." | "..")
                    || segment.contains(['\\', '%', '?', '#'])
                    || segment.chars().any(char::is_control)
            })
        })
}

fn redact_pat(value: &mut Value, token: &str) {
    match value {
        Value::String(text) => *text = text.replace(token, "[redacted]"),
        Value::Array(rows) => rows.iter_mut().for_each(|row| redact_pat(row, token)),
        Value::Object(fields) => {
            *fields = std::mem::take(fields)
                .into_iter()
                .map(|(key, mut value)| {
                    redact_pat(&mut value, token);
                    (key.replace(token, "[redacted]"), value)
                })
                .collect();
        }
        _ => {}
    }
}

/// One project's GitLab world. `project_id` is the GitLab numeric id or
/// URL-encoded path; the caller supplies it from a loaded list.
pub struct GitLab {
    transport: Transport,
    legacy_link_origin: Option<String>,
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

    /// Build a legacy client for tests that inject a fixture token.
    pub fn from_env_with(token: &str, endpoints: GitLabEndpoints) -> Result<Self, ForgeApiError> {
        if token.trim().is_empty() {
            return Err(ForgeApiError::NoToken("empty token".to_string()));
        }
        Self::rest(token, endpoints.api, false)
    }

    /// Use a stored PAT only at the controller-selected API origin.
    pub fn from_stored_pat(token: &str, endpoints: GitLabEndpoints) -> Result<Self, ForgeApiError> {
        let parse = |raw: &str| {
            Url::parse(raw).ok().filter(|url| {
                let loopback = url.host_str().is_some_and(|host| {
                    host == "localhost"
                        || host
                            .trim_matches(['[', ']'])
                            .parse::<std::net::IpAddr>()
                            .is_ok_and(|addr| addr.is_loopback())
                });
                (url.scheme() == "https" || (url.scheme() == "http" && loopback))
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
        };
        let origin_error = || ForgeApiError::Network("invalid GitLab API origin".into());
        let api = parse(&endpoints.api).ok_or_else(origin_error)?;
        let web = parse(&endpoints.web).ok_or_else(origin_error)?;
        if api.origin() != web.origin() {
            return Err(origin_error());
        }
        Self::rest(token, api.to_string(), true)
    }

    /// Use the host's glab sign-in, without accepting ambient tokens.
    pub fn from_glab(host: &str) -> Result<Self, ForgeApiError> {
        if host.contains(':') {
            return Err(ForgeApiError::Network(
                "use a stored GitLab PAT for an origin with a custom port".into(),
            ));
        }
        if host.len() > 253
            || !host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
        {
            return Err(ForgeApiError::Network("invalid glab hostname".into()));
        }
        Ok(Self {
            transport: Transport::Glab {
                host: host.to_ascii_lowercase(),
            },
            legacy_link_origin: None,
        })
    }

    pub(crate) fn can_comment(&self) -> bool {
        matches!(self.transport, Transport::Rest { .. })
    }

    pub(crate) fn bind_link_origin(mut self, origin: String) -> Self {
        self.legacy_link_origin = Some(origin);
        self
    }

    pub(crate) fn permits_link_url(&self, link: &str) -> bool {
        if !self.scoped() && self.legacy_link_origin.is_none() {
            return true;
        }
        let Ok(url) = Url::parse(link) else {
            return false;
        };
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
            return false;
        }
        match &self.transport {
            Transport::Rest { api, .. } => {
                Url::parse(self.legacy_link_origin.as_deref().unwrap_or(api))
                    .is_ok_and(|api| url.origin() == api.origin())
            }
            Transport::Glab { host } => url.host_str() == Some(host) && url.port().is_none(),
        }
    }

    fn rest(token: &str, api: String, scoped: bool) -> Result<Self, ForgeApiError> {
        let invalid = || ForgeApiError::Network("invalid GitLab token".into());
        let mut token = HeaderValue::from_str(token.trim()).map_err(|_| invalid())?;
        if token.is_empty() || token.to_str().is_err() {
            return Err(invalid());
        }
        token.set_sensitive(true);
        Ok(Self {
            transport: Transport::Rest { api, token, scoped },
            legacy_link_origin: None,
        })
    }

    fn scoped(&self) -> bool {
        !matches!(self.transport, Transport::Rest { scoped: false, .. })
    }

    fn pat(&self) -> Option<&str> {
        match &self.transport {
            Transport::Rest {
                token,
                scoped: true,
                ..
            } => token.to_str().ok(),
            _ => None,
        }
    }

    fn project_path(&self, project_id: &str) -> Result<String, ForgeApiError> {
        if self.scoped()
            && (project_id.contains(['/', '?', '&', '=']) || !safe_endpoint(project_id))
        {
            return Err(ForgeApiError::Network("invalid GitLab project ID".into()));
        }
        Ok(format!("projects/{project_id}"))
    }

    fn wire(
        &self,
        method: Method,
        path: &str,
        json_body: Option<Value>,
        no_redirect: bool,
    ) -> Result<WireResponse, ForgeApiError> {
        let path = if self.scoped() {
            if !safe_endpoint(path) {
                return Err(ForgeApiError::Network("invalid GitLab API path".into()));
            }
            path
        } else {
            path.trim_start_matches('/')
        };
        let read = method == Method::GET;
        match &self.transport {
            Transport::Rest { api, token, scoped } if !scoped || read || method == Method::POST => {
                let request = client(no_redirect || *scoped, *scoped, !read)?
                    .request(method, format!("{}/{path}", api.trim_end_matches('/')))
                    .header("PRIVATE-TOKEN", token.clone());
                let request = if let Some(body) = json_body {
                    request.json(&body)
                } else {
                    request
                };
                request
                    .send()
                    .map(WireResponse::Rest)
                    .map_err(|error| network_error(*scoped, error))
            }
            Transport::Glab { host } if read => {
                let output = crate::forge_cli::glab_read(host, path, path.ends_with("/trace"))
                    .map_err(|error| {
                        use crate::forge_cli::CliForgeError;
                        match error {
                            CliForgeError::Missing(_) | CliForgeError::KeyringBlocked => {
                                ForgeApiError::Network(error.to_string())
                            }
                            _ => ForgeApiError::Network(
                                "glab API call failed; check host sign-in".into(),
                            ),
                        }
                    })?;
                WireResponse::from_glab(output)
            }
            _ => Err(ForgeApiError::Http(
                403,
                "operation unavailable for this GitLab credential".into(),
            )),
        }
    }

    fn checked_value(
        &self,
        response: WireResponse,
        path: &str,
        read: bool,
    ) -> Result<WireResponse, ForgeApiError> {
        let status = response.status();
        match status {
            200..=299 => Ok(response),
            _ if self.scoped() => Err(response_error(status)),
            401 => Err(ForgeApiError::Unauthorized),
            403 | 429 if read => Err(response_error(status)),
            404 => Err(ForgeApiError::NotFound(path.to_string())),
            _ => {
                let WireResponse::Rest(response) = response else {
                    unreachable!()
                };
                let body = response
                    .text()
                    .map_err(|error| decode_error(false, error))?;
                Err(ForgeApiError::Http(
                    status,
                    crate::traces::TraceStore::redact(&body)
                        .chars()
                        .take(300)
                        .collect(),
                ))
            }
        }
    }

    fn value(&self, response: WireResponse) -> Result<Value, ForgeApiError> {
        let mut value = response.value(self.scoped())?;
        if let Some(token) = self.pat() {
            redact_pat(&mut value, token);
        }
        Ok(value)
    }

    fn get(&self, path: &str) -> Result<Value, ForgeApiError> {
        let response = self.wire(Method::GET, path, None, false)?;
        let value = self.value(self.checked_value(response, path, true)?)?;
        if self.scoped() && !value.is_object() {
            return Err(decode_error(true, ""));
        }
        Ok(value)
    }

    fn forge_read(&self, path: &str) -> Result<WireResponse, ForgeError> {
        let response = self
            .wire(Method::GET, path, None, true)
            .map_err(forge_error)?;
        if response.status() == 429 {
            return Err(ForgeError::RateLimited(
                response
                    .header("retry-after")
                    .and_then(crate::forge_cli::retry_delay)
                    .unwrap_or(Duration::from_secs(60)),
            ));
        }
        if (300..=399).contains(&response.status()) {
            return Err(ForgeError::Read("Forge request redirected".into()));
        }
        if (200..=299).contains(&response.status()) {
            return Ok(response);
        }
        Err(forge_error(response_error(response.status())))
    }

    pub(crate) fn forge_json(&self, path: &str) -> Result<Value, ForgeError> {
        self.value(self.forge_read(path)?).map_err(forge_error)
    }

    pub(crate) fn forge_page(
        &self,
        path: &str,
        page: u64,
        per_page: usize,
    ) -> Result<(Vec<Value>, Option<u64>), ForgeError> {
        let separator = if path.contains('?') { '&' } else { '?' };
        let response =
            self.forge_read(&format!("{path}{separator}per_page={per_page}&page={page}"))?;
        self.page(response, page, per_page, true)
            .map_err(forge_error)
    }

    pub fn status(
        &self,
        project: &str,
        pr: u64,
    ) -> Result<crate::forge::ChangeStatus, crate::forge::ForgeError> {
        let path = format!("projects/{}", url_encode(project));
        let mr = self.forge_json(&format!("{path}/merge_requests/{pr}"))?;
        let mut jobs = Vec::new();
        if let Some(id) = mr["head_pipeline"]["id"].as_u64() {
            let mut page = Some(1);
            while let Some(index) = page {
                let (rows, next) =
                    self.forge_page(&format!("{path}/pipelines/{id}/jobs"), index, 100)?;
                page = next;
                jobs.extend(rows);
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
        let log = match response {
            WireResponse::Glab { body, .. } => crate::forge_cli::read_tail(body.as_bytes(), 4096),
            WireResponse::Rest(response) => {
                // Keep enough extra bytes to redact a token that spans the
                // beginning of the returned log tail.
                let limit = 4096 + self.pat().map_or(0, str::len);
                crate::forge_cli::read_tail(response, limit)
            }
        }
        .map_err(|_| ForgeError::Read("GitLab job trace could not be read".into()))?;
        let Some(token) = self.pat() else {
            return Ok(Some(log));
        };
        let log = log.replace(token, "[redacted]");
        let log = crate::forge_cli::read_tail(log.as_bytes(), 4096)
            .map_err(crate::forge_cli::read_error)?;
        Ok(Some(log))
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        json_body: Value,
    ) -> Result<Value, ForgeApiError> {
        let response = self.wire(method, path, Some(json_body), false)?;
        self.value(self.checked_value(response, path, false)?)
    }

    pub(crate) fn open_secondary_draft(
        &self,
        repo: &str,
        body: Value,
    ) -> Result<Value, ForgeApiError> {
        self.request(
            Method::POST,
            &format!("projects/{}/merge_requests", url_encode(repo)),
            body,
        )
    }

    fn list_page(
        &self,
        path: &str,
        query: &str,
        page: u64,
    ) -> Result<(Vec<Value>, Option<u64>), ForgeApiError> {
        let separator = if query.is_empty() { "" } else { "&" };
        let endpoint = format!("{path}?{query}{separator}per_page={MAX_PER_PAGE}&page={page}");
        let response = self.wire(Method::GET, &endpoint, None, false)?;
        self.page(
            self.checked_value(response, path, true)?,
            page,
            MAX_PER_PAGE,
            self.scoped(),
        )
    }

    fn page(
        &self,
        response: WireResponse,
        page: u64,
        per_page: usize,
        require_list: bool,
    ) -> Result<(Vec<Value>, Option<u64>), ForgeApiError> {
        let next = response.next_page(page);
        let items = match self.value(response)? {
            Value::Array(items) => items,
            _ if !require_list => Vec::new(),
            _ => return Err(decode_error(self.scoped(), "expected a list")),
        };
        let next = next.unwrap_or_else(|| {
            (items.len() == per_page)
                .then(|| page.checked_add(1))
                .flatten()
        });
        Ok((items, next))
    }

    /// Who the token belongs to. The natural first call to check a token.
    pub fn whoami(&self) -> Result<GitLabIdentity, ForgeApiError> {
        let value = self.get("user")?;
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
        let project = self.project_path(project_id)?;
        let mut query = format!("state={}", state_encode(state));
        if let Some(labels) = labels.filter(|value| !value.trim().is_empty()) {
            query.push_str(&format!("&labels={}", url_encode(labels)));
        }
        query.push_str("&order_by=updated_at");
        let (items, next) = self.list_page(&format!("{project}/issues"), &query, page.max(1))?;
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
        let project = self.project_path(project_id)?;
        let query = format!("state={}&order_by=updated_at", state_encode(state));
        let (items, next) =
            self.list_page(&format!("{project}/merge_requests"), &query, page.max(1))?;
        Ok((items.iter().map(parse_merge_request).collect(), next))
    }

    pub fn merge_request(
        &self,
        project_id: &str,
        iid: u64,
    ) -> Result<GitLabMergeRequest, ForgeApiError> {
        let project = self.project_path(project_id)?;
        Ok(parse_merge_request(
            &self.get(&format!("{project}/merge_requests/{iid}"))?,
        ))
    }

    pub fn issue(&self, project_id: &str, iid: u64) -> Result<GitLabIssue, ForgeApiError> {
        let project = self.project_path(project_id)?;
        Ok(parse_issue(&self.get(&format!("{project}/issues/{iid}"))?))
    }

    /// Discussion notes on an issue or merge request, oldest first.
    pub fn comments(
        &self,
        project_id: &str,
        kind: ForgeItem,
        iid: u64,
        page: u64,
    ) -> Result<(Vec<GitLabComment>, Option<u64>), ForgeApiError> {
        let project = self.project_path(project_id)?;
        let path = format!("{project}/{}/{iid}/notes", kind.path());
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
        let project = self.project_path(project_id)?;
        let (items, next) =
            self.list_page(&format!("{project}/repository/branches"), "", page.max(1))?;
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
        let project = self.project_path(project_id)?;
        let value = self.request(
            reqwest::Method::POST,
            &format!("{project}/{}/{iid}/notes", kind.path()),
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
        let project = self.project_path(project_id)?;
        Ok(parse_issue(&self.request(
            reqwest::Method::PUT,
            &format!("{project}/issues/{iid}"),
            body,
        )?))
    }

    /// Accept a merge request. `merge_when_pipeline_succeeds` is not set, so a
    /// failing pipeline refuses the merge server-side.
    pub fn merge(&self, project_id: &str, iid: u64) -> Result<GitLabMergeRequest, ForgeApiError> {
        let project = self.project_path(project_id)?;
        Ok(parse_merge_request(&self.request(
            reqwest::Method::PUT,
            &format!("{project}/merge_requests/{iid}/merge"),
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
            "--end-of-options",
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
            .args([
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--end-of-options",
                base,
                "--",
                name,
            ])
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
