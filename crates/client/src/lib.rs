//! HTTP client for a running Entropy controller. No controller state is opened.

mod forge;
mod stream;
mod updates;
pub use forge::ConnectedForgeSource;
pub use stream::{ChatEvent, ChatStream};
pub use updates::{PublishedRelease, UpdateCheck, UpdateStatus};

use reqwest::{header, Method, Response, Url};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid controller URL or authentication header")]
    Configuration,
    #[error("controller request failed")]
    Transport,
    #[error("controller returned HTTP {0}")]
    Http(u16),
    #[error("controller does not support this operation")]
    Unsupported,
    #[error("invalid controller response: {0}")]
    Wire(&'static str),
}

/// Explicit credentials, not included in client debug output.
pub enum Auth<'a> {
    None,
    Bearer(&'a str),
    SessionCookie(&'a str),
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: Url,
}

#[derive(Debug, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub directory: Option<String>,
    /// The enrolled SSH remote location; null for a local project. Present
    /// only on controllers that know the SSH workspace surface.
    #[serde(default)]
    pub ssh_location: Option<SshLocation>,
    pub git_url: Option<String>,
    pub default_branch: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Card {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub body: String,
    pub status: CardStatus,
    pub priority: i32,
    pub dependencies: Vec<String>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CardStatus {
    Draft,
    Ready,
    Running,
    PlanReady,
    Paused,
    Blocked,
    Review,
    Done,
    Canceled,
    Triage,
    Todo,
    Archived,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
pub struct Session {
    pub id: String,
    pub project: String,
    pub agent: String,
    pub goal: String,
    pub profile_id: String,
    pub status: SessionStatus,
    pub card_id: Option<String>,
}

/// The resource cleanup state of a committed stop. Legacy controllers omit
/// the whole receipt, so `cleanup` stays optional everywhere.
#[derive(Debug, Clone, Deserialize)]
pub struct CleanupReceipt {
    pub state: String,
    #[serde(default)]
    pub error: Option<String>,
}

/// The controller's stop receipt: the stop is committed; a failed cleanup is
/// reported, never a failed stop.
#[derive(Debug, Clone, Deserialize)]
pub struct StopReceipt {
    pub session_id: String,
    pub status: String,
    #[serde(default)]
    pub cleanup: Option<CleanupReceipt>,
}

/// The known lower bound in USD and the number of calls with unknown cost.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Spend {
    pub known_usd: f64,
    pub unpriced_calls: u64,
}

#[derive(Deserialize)]
struct Spending {
    spend: Spend,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    Running,
    Waiting,
    Stopped,
    Completed,
    Failed,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
pub struct Access {
    pub required: bool,
    pub principal: Option<Principal>,
}

#[derive(Debug, Deserialize)]
pub struct Principal {
    pub name: String,
    pub role: Role,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer,
    Operator,
    Admin,
    Owner,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
pub struct Check {
    pub name: String,
    pub passed: bool,
}

#[derive(Debug, Deserialize)]
pub struct TranscriptEntry {
    pub role: String,
    pub text: String,
    pub reverted: bool,
}

#[derive(Debug, Deserialize)]
pub struct PendingInteraction {
    #[serde(flatten)]
    pub request: InteractionRequest,
    pub project_id: String,
}

#[derive(Debug, Deserialize)]
pub struct Notification {
    pub id: String,
    pub title: String,
    pub body: String,
    pub read: bool,
}

#[derive(Clone, Deserialize)]
pub struct ForegroundRegistration {
    pub controller_id: String,
    pub registration_id: String,
    pub expires_at: i64,
    pub muted_projects: Vec<String>,
}

#[derive(Deserialize)]
pub struct ForegroundInbox {
    pub registration: ForegroundRegistration,
    pub notifications: Vec<Notification>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Guidance {
    Steer,
    Queue,
}

#[derive(Debug, Serialize)]
pub struct NewSession<'a> {
    pub project: &'a str,
    pub goal: &'a str,
    pub profile_id: &'a str,
}

#[derive(Debug, Serialize)]
pub struct NewProject<'a> {
    pub name: &'a str,
}

#[derive(Default, Debug, Serialize)]
pub struct NewCard<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub priority: i32,
    pub dependencies: &'a [String],
}

#[derive(Default, Debug, Serialize)]
pub struct Chat<'a> {
    pub project_id: &'a str,
    pub input: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route_key: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub record_session: bool,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub attachment_ids: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor: Option<EditorCapabilities>,
}

#[derive(Debug, Serialize)]
pub struct EditorCapabilities {
    pub read: bool,
    pub write: bool,
}

#[derive(Debug, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Deserialize)]
pub struct ToolResult {
    pub id: String,
    pub name: String,
    pub output: String,
    pub truncated: bool,
}

#[derive(Debug, Deserialize)]
pub struct Approval {
    pub id: String,
    pub name: String,
    pub request_id: String,
    pub arguments: Value,
    pub resources: Vec<Value>,
    #[serde(default)]
    pub remember_options: Vec<String>,
}

/// A scope the controller can offer for a remembered approval.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalScope {
    Session,
    Project,
}

#[derive(Debug, Deserialize)]
pub struct InteractionRequest {
    pub id: String,
    pub kind: String,
    pub payload: Value,
}

#[derive(Debug, Deserialize)]
pub struct PlanEntry {
    pub content: String,
    pub priority: String,
    pub status: String,
}

#[derive(Debug, Deserialize)]
pub struct EditorRequest {
    pub request_id: String,
    pub path: String,
    #[serde(flatten)]
    pub operation: EditorOperation,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum EditorOperation {
    Read { line: Option<u32>, limit: u32 },
    Write { content: String },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EditorResult<'a> {
    Content(&'a str),
    Written,
    Declined,
}

#[derive(Debug, Deserialize)]
pub struct ChatResponse {
    pub text: String,
    pub thinking: Option<String>,
    pub error: Option<String>,
    pub session_id: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct TrajectoryFilters {
    pub project: Option<String>,
    pub profile: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub outcome: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub dry_run: bool,
    pub include_user_model: bool,
}

/// A confirmed or candidate Ed25519 host key as the controller returns it:
/// the wire key in `ssh-ed25519 <base64>` form and its `SHA256:` fingerprint.
#[derive(Debug, Clone, Deserialize)]
pub struct SshHostKeyPin {
    pub key: String,
    pub fingerprint: String,
}

/// One agent-only identity: `key_ref` is the `SHA256:` fingerprint of the
/// public key. Serialize because enrollment input carries the same shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshAgentKey {
    pub key_ref: String,
    pub public_key: String,
}

/// One enrolled SSH connection profile. Key material never travels here:
/// references and public keys only.
#[derive(Debug, Clone, Deserialize)]
pub struct SshProfile {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub alias: String,
    pub address: String,
    pub user: String,
    pub port: u16,
    pub key_refs: Vec<String>,
    pub agent_keys: Vec<SshAgentKey>,
    pub jump: Option<String>,
    pub pin: Option<SshHostKeyPin>,
    pub candidate: Option<SshHostKeyPin>,
}

/// Agent-only profiles send an explicit empty installed-key list.
#[derive(Debug, Serialize)]
pub struct NewSshProfile<'a> {
    pub project_id: &'a str,
    pub name: &'a str,
    pub alias: &'a str,
    pub address: &'a str,
    pub user: &'a str,
    pub port: u16,
    pub key_refs: &'a [String],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub agent_keys: &'a [SshAgentKey],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jump: Option<&'a str>,
}

/// Result of generating a dedicated controller key pair.
#[derive(Debug, Clone, Deserialize)]
pub struct SshGeneratedKey {
    pub key_ref: String,
    pub public_key: String,
    pub fingerprint: String,
}

/// A Linux helper architecture label. Unknown future labels degrade to
/// `Unknown` instead of failing the whole response.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
pub enum SshHelperArch {
    X86_64,
    Aarch64,
    #[serde(other)]
    Unknown,
}

/// The durable record of one installed helper, as provision returns it.
#[derive(Debug, Clone, Deserialize)]
pub struct SshInstallation {
    pub project_id: String,
    pub profile_id: String,
    pub host_fingerprint: String,
    pub arch: SshHelperArch,
    pub digest: String,
    pub remote_path: String,
    pub installed_at: u64,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SshEntryKind {
    Directory,
    File,
    Symlink,
    #[serde(other)]
    Unknown,
}

/// One remote directory entry from the browse surface.
#[derive(Debug, Clone, Deserialize)]
pub struct SshBrowseEntry {
    pub name: String,
    pub path: String,
    pub kind: SshEntryKind,
    pub size: u64,
    pub modified: Option<String>,
}

/// The canonical directory plus its entries and checkout flag.
#[derive(Debug, Clone, Deserialize)]
pub struct SshBrowseResult {
    pub directory: String,
    pub entries: Vec<SshBrowseEntry>,
    pub checkout: bool,
}

/// The enrolled SSH remote location of a project. Serialize because the
/// guarded location transition echoes the last seen location back.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct SshLocation {
    pub profile_id: String,
    pub directory: String,
}

/// One guarded project location transition: attach, relocate or detach.
/// Supply a profile plus a directory to attach or relocate; supply neither
/// to detach. The `expected_*` fields carry the last seen state, or null
/// for the first attach.
#[derive(Debug, Serialize)]
pub struct SshLocationChange<'a> {
    pub project: &'a str,
    pub profile_id: Option<&'a str>,
    pub directory: Option<&'a str>,
    pub approved: bool,
    pub expected_directory: Option<&'a str>,
    pub expected_ssh_location: Option<&'a SshLocation>,
}

impl Client {
    pub fn new(url: &str, auth: Auth<'_>) -> Result<Self, Error> {
        Self::connect(url, auth, false)
    }

    /// Contact the bundled controller without sending its cookie to a proxy.
    pub fn loopback(url: &str, auth: Auth<'_>) -> Result<Self, Error> {
        Self::connect(url, auth, true)
    }

    fn connect(url: &str, auth: Auth<'_>, loopback: bool) -> Result<Self, Error> {
        let base = Url::parse(url).map_err(|_| Error::Configuration)?;
        if !matches!(base.scheme(), "http" | "https")
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || (loopback && base.host_str() != Some("127.0.0.1"))
        {
            return Err(Error::Configuration);
        }
        let mut headers = header::HeaderMap::new();
        let auth = match auth {
            Auth::None => None,
            Auth::Bearer(token) => Some((header::AUTHORIZATION, format!("Bearer {token}"))),
            Auth::SessionCookie(token) if !token.contains([';', ',', ' ', '\t']) => {
                Some((header::COOKIE, format!("entropy_session={token}")))
            }
            Auth::SessionCookie(_) => return Err(Error::Configuration),
        };
        if let Some((name, value)) = auth {
            let mut value =
                header::HeaderValue::from_str(&value).map_err(|_| Error::Configuration)?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        let builder = reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none());
        let http = if loopback {
            builder.no_proxy()
        } else {
            builder
        }
        .build()
        .map_err(|_| Error::Configuration)?;
        Ok(Self { http, base })
    }

    async fn request(
        &self,
        method: Method,
        path: &[&str],
        body: Option<&impl Serialize>,
    ) -> Result<Response, Error> {
        let mut url = self.base.clone();
        {
            let mut segments = url.path_segments_mut().map_err(|_| Error::Configuration)?;
            segments.pop_if_empty().push("api");
            for segment in path {
                if segment.is_empty()
                    || segment.contains(['/', '\\'])
                    || matches!(*segment, "." | "..")
                {
                    return Err(Error::Configuration);
                }
                segments.push(segment);
            }
        }
        let mut req = self.http.request(method, url);
        if path != ["chat", "stream"] && path != ["export", "trajectories"] {
            req = req.timeout(Duration::from_secs(15));
        }
        if let Some(body) = body {
            req = req.json(body);
        }
        let response = req.send().await.map_err(|_| Error::Transport)?;
        if !response.status().is_success() {
            return Err(Error::Http(response.status().as_u16()));
        }
        Ok(response)
    }

    async fn get<T: DeserializeOwned>(&self, path: &[&str]) -> Result<T, Error> {
        self.request(Method::GET, path, None::<&Value>)
            .await?
            .json()
            .await
            .map_err(|_| Error::Wire("expected JSON"))
    }

    async fn post<T: DeserializeOwned>(
        &self,
        path: &[&str],
        body: &impl Serialize,
    ) -> Result<T, Error> {
        self.request(Method::POST, path, Some(body))
            .await?
            .json()
            .await
            .map_err(|_| Error::Wire("expected JSON"))
    }

    pub async fn projects(&self) -> Result<Vec<Project>, Error> {
        self.get(&["projects"]).await
    }

    pub async fn enable_foreground(&self) -> Result<ForegroundRegistration, Error> {
        self.post(&["foreground", "registrations"], &json!({}))
            .await
    }

    pub async fn foreground_inbox(&self, id: &str) -> Result<ForegroundInbox, Error> {
        self.get(&["foreground", "registrations", id, "notifications"])
            .await
    }

    pub async fn foreground_mutes(
        &self,
        id: &str,
        projects: &[String],
    ) -> Result<ForegroundRegistration, Error> {
        self.request(
            Method::PUT,
            &["foreground", "registrations", id, "mutes"],
            Some(&json!({"muted_projects": projects})),
        )
        .await?
        .json()
        .await
        .map_err(|_| Error::Wire("expected registration"))
    }

    pub async fn disable_foreground(&self, id: &str) -> Result<(), Error> {
        self.request(
            Method::DELETE,
            &["foreground", "registrations", id],
            None::<&Value>,
        )
        .await?;
        Ok(())
    }

    pub async fn access(&self) -> Result<Access, Error> {
        self.get(&["auth", "state"]).await
    }

    /// Check the panel entry point without following redirects or executing HTML.
    /// A controller can serve the API without hosting the operator panel.
    pub async fn check_panel(&self) -> Result<(), Error> {
        let response = self
            .http
            .get(self.base.clone())
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        if !response.status().is_success() {
            return Err(Error::Http(response.status().as_u16()));
        }
        let mime = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default();
        if !mime
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("text/html")
        {
            return Err(Error::Wire(
                "the controller does not serve an HTML panel here",
            ));
        }
        Ok(())
    }

    pub async fn resource_guard(&self) -> Result<Value, Error> {
        self.get(&["resources"]).await
    }

    pub async fn session_naming(&self) -> Result<Value, Error> {
        self.get(&["settings", "session-naming"]).await
    }

    pub async fn set_session_naming(&self, settings: &Value) -> Result<Value, Error> {
        self.request(Method::PUT, &["settings", "session-naming"], Some(settings))
            .await?
            .json()
            .await
            .map_err(|_| Error::Wire("expected naming settings"))
    }

    pub async fn set_resource_guard(&self, settings: &Value) -> Result<Value, Error> {
        self.resource_write(Method::PUT, &["resources", "settings"], Some(settings))
            .await
    }

    pub async fn set_resource_capacity(&self, name: &str, capacity: u16) -> Result<Value, Error> {
        self.resource_write(
            Method::PUT,
            &["resources", name],
            Some(&json!({ "capacity":capacity })),
        )
        .await
    }

    pub async fn remove_resource(&self, name: &str) -> Result<Value, Error> {
        self.resource_write(Method::DELETE, &["resources", name], None)
            .await
    }

    pub async fn cancel_resource_ticket(&self, ticket: &str) -> Result<Value, Error> {
        self.resource_write(
            Method::POST,
            &["resources", "tickets", ticket, "cancel"],
            None,
        )
        .await
    }

    async fn resource_write(
        &self,
        method: Method,
        path: &[&str],
        input: Option<&Value>,
    ) -> Result<Value, Error> {
        self.request(method, path, input)
            .await?
            .json()
            .await
            .map_err(|_| Error::Wire("expected resource guard status"))
    }

    pub async fn new_project(&self, input: &NewProject<'_>) -> Result<Project, Error> {
        self.post(&["projects"], input).await
    }

    pub async fn cards(&self, project: &str) -> Result<Vec<Card>, Error> {
        self.get(&["projects", project, "cards"]).await
    }

    pub async fn card(&self, id: &str) -> Result<Card, Error> {
        self.get(&["cards", id]).await
    }

    /// Lifetime spend across this card's attempts and delegated children.
    pub async fn card_spend(&self, id: &str) -> Result<Option<Spend>, Error> {
        self.spend(&["cards", id, "spending"]).await
    }

    /// Spend for one session, including its nested subagent calls.
    pub async fn session_spend(&self, id: &str) -> Result<Option<Spend>, Error> {
        self.spend(&["sessions", id, "spending"]).await
    }

    async fn spend(&self, path: &[&str]) -> Result<Option<Spend>, Error> {
        match self.get::<Spending>(path).await {
            Ok(row) => Ok(Some(row.spend)),
            Err(Error::Http(404)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub async fn checks(&self, card: &str) -> Result<Vec<Check>, Error> {
        self.get(&["checks", card]).await
    }

    pub async fn new_card(&self, project: &str, input: &NewCard<'_>) -> Result<Card, Error> {
        self.post(&["projects", project, "cards"], input).await
    }

    pub async fn sessions(&self) -> Result<Vec<Session>, Error> {
        self.get(&["sessions"]).await
    }

    pub async fn session(&self, id: &str) -> Result<Session, Error> {
        self.get(&["sessions", id]).await
    }

    pub async fn transcript(&self, id: &str) -> Result<Vec<TranscriptEntry>, Error> {
        self.get(&["sessions", id, "transcript"]).await
    }

    pub async fn guide(&self, session: &str, kind: Guidance, text: &str) -> Result<(), Error> {
        self.request(
            Method::POST,
            &["sessions", session, "inject"],
            Some(&json!({"kind":kind,"text":text})),
        )
        .await?;
        Ok(())
    }

    pub async fn pending_interactions(&self) -> Result<Vec<PendingInteraction>, Error> {
        self.get(&["interactions"]).await
    }

    pub async fn notifications(&self) -> Result<Vec<Notification>, Error> {
        self.get(&["notifications"]).await
    }

    pub async fn new_session(&self, input: &NewSession<'_>) -> Result<Session, Error> {
        self.post(&["sessions"], input).await
    }

    pub async fn stop(&self, session: &str, project: &str) -> Result<StopReceipt, Error> {
        self.post(
            &["sessions", session, "stop"],
            &json!({"project_id": project}),
        )
        .await
    }

    pub async fn decide_approval(&self, id: &str, approve: bool) -> Result<(), Error> {
        let action = if approve { "approve" } else { "deny" };
        self.request(
            Method::POST,
            &["permissions", "approvals", id, action],
            Some(&json!({})),
        )
        .await?;
        Ok(())
    }

    /// Approve once, or remember the approval at an advertised scope.
    pub async fn approve_with_scope(
        &self,
        id: &str,
        scope: Option<ApprovalScope>,
    ) -> Result<(), Error> {
        let Some(scope) = scope else {
            return self.decide_approval(id, true).await;
        };
        self.request(
            Method::POST,
            &["permissions", "approvals", id, "approve"],
            Some(&json!({"remember": scope})),
        )
        .await?;
        Ok(())
    }

    pub async fn answer_interaction(&self, id: &str, answer: Option<&Value>) -> Result<(), Error> {
        let action = if answer.is_some() {
            "answer"
        } else {
            "decline"
        };
        let body = answer.map_or(json!({}), |answer| json!({"answer":answer}));
        self.request(Method::POST, &["interactions", id, action], Some(&body))
            .await?;
        Ok(())
    }

    pub async fn editor_result(&self, id: &str, result: &EditorResult<'_>) -> Result<(), Error> {
        self.request(Method::POST, &["chat", "editor", id], Some(result))
            .await?;
        Ok(())
    }

    pub async fn chat(&self, input: &Chat<'_>) -> Result<ChatStream, Error> {
        let response = self
            .request(Method::POST, &["chat", "stream"], Some(input))
            .await?;
        ChatStream::new(response)
    }

    pub async fn export_trajectories(
        &self,
        filters: &TrajectoryFilters,
    ) -> Result<ResponseBody, Error> {
        let response = self
            .request(Method::POST, &["export", "trajectories"], Some(filters))
            .await?;
        Ok(ResponseBody(response))
    }

    /// SSH profiles enrolled for one project. The project query parameter
    /// is required by the catalogue; an unknown project is a 404.
    pub async fn ssh_profiles(&self, project: &str) -> Result<Vec<SshProfile>, Error> {
        self.get_with_query(&["ssh", "profiles"], &[("project", project)])
            .await
    }

    /// Enroll one connection profile. Key material never leaves the
    /// controller; only references and public keys are sent.
    pub async fn new_ssh_profile(&self, input: &NewSshProfile<'_>) -> Result<SshProfile, Error> {
        self.post(&["ssh", "profiles"], input).await
    }

    /// Scan one profile's host: the controller records the observed
    /// candidate and never trusts a caller-supplied key.
    pub async fn scan_ssh_profile(
        &self,
        project: &str,
        profile: &str,
    ) -> Result<SshProfile, Error> {
        self.post(
            &["ssh", "profiles", profile, "scan"],
            &json!({"project": project}),
        )
        .await
    }

    /// Confirm the scanned candidate by the exact `SHA256:` fingerprint
    /// the operator read.
    pub async fn confirm_ssh_profile(
        &self,
        project: &str,
        profile: &str,
        fingerprint: &str,
    ) -> Result<SshProfile, Error> {
        self.post(
            &["ssh", "profiles", profile, "confirm"],
            &json!({"project": project, "fingerprint": fingerprint}),
        )
        .await
    }

    /// Generate a dedicated controller key pair. The route takes no body.
    pub async fn generate_ssh_key(&self) -> Result<SshGeneratedKey, Error> {
        self.request(Method::POST, &["ssh", "keys", "generate"], None::<&Value>)
            .await?
            .json()
            .await
            .map_err(|_| Error::Wire("expected generated key"))
    }

    /// Installed controller key references (names only), sorted.
    pub async fn installed_ssh_keys(&self) -> Result<Vec<String>, Error> {
        self.get(&["ssh", "keys"]).await
    }

    /// Trusted controller SSH agent identities; empty when no agent runs.
    pub async fn ssh_agent_keys(&self) -> Result<Vec<SshAgentKey>, Error> {
        self.get(&["ssh", "agent-keys"]).await
    }

    /// The explicit, approved install of the trusted adjacent helper for
    /// one profile. Only `approved: true` installs.
    pub async fn provision_ssh_workspace(
        &self,
        project: &str,
        profile: &str,
        approved: bool,
    ) -> Result<SshInstallation, Error> {
        self.post(
            &["ssh", "provision"],
            &json!({"project": project, "profile_id": profile, "approved": approved}),
        )
        .await
    }

    /// List one remote directory over the helper session. An empty
    /// `directory` starts at the remote home.
    pub async fn browse_ssh_workspace(
        &self,
        project: &str,
        profile: &str,
        directory: &str,
    ) -> Result<SshBrowseResult, Error> {
        self.post(
            &["ssh", "browse"],
            &json!({"project": project, "profile_id": profile, "directory": directory}),
        )
        .await
    }

    /// One guarded project location transition: attach, relocate or
    /// detach. The expected fields carry the last seen state so a stale
    /// read is refused instead of clobbered.
    pub async fn set_ssh_location(&self, change: &SshLocationChange<'_>) -> Result<Project, Error> {
        self.post(&["ssh", "location"], change).await
    }

    /// GET with an encoded query string. Segment validation and the
    /// success-status rule match `request`; only the query differs.
    async fn get_with_query<T: DeserializeOwned>(
        &self,
        path: &[&str],
        query: &[(&str, &str)],
    ) -> Result<T, Error> {
        let mut url = self.base.clone();
        {
            let mut segments = url.path_segments_mut().map_err(|_| Error::Configuration)?;
            segments.pop_if_empty().push("api");
            for segment in path {
                if segment.is_empty()
                    || segment.contains(['/', '\\'])
                    || matches!(*segment, "." | "..")
                {
                    return Err(Error::Configuration);
                }
                segments.push(segment);
            }
        }
        {
            let mut pairs = url.query_pairs_mut();
            for (name, value) in query {
                pairs.append_pair(name, value);
            }
        }
        let response = self
            .http
            .get(url)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        if !response.status().is_success() {
            return Err(Error::Http(response.status().as_u16()));
        }
        response
            .json()
            .await
            .map_err(|_| Error::Wire("expected JSON"))
    }
}

/// Read an export in chunks without buffering the whole response in the client.
pub struct ResponseBody(Response);

impl ResponseBody {
    pub async fn next(&mut self) -> Result<Option<impl AsRef<[u8]>>, Error> {
        self.0.chunk().await.map_err(|_| Error::Transport)
    }
}
