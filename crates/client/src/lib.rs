//! HTTP client for a running Entropy controller. No controller state is opened.

mod stream;
pub use stream::{ChatEvent, ChatStream};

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

impl Client {
    pub fn new(url: &str, auth: Auth<'_>) -> Result<Self, Error> {
        let base = Url::parse(url).map_err(|_| Error::Configuration)?;
        if !matches!(base.scheme(), "http" | "https")
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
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
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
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

    pub async fn new_project(&self, input: &NewProject<'_>) -> Result<Project, Error> {
        self.post(&["projects"], input).await
    }

    pub async fn cards(&self, project: &str) -> Result<Vec<Card>, Error> {
        self.get(&["projects", project, "cards"]).await
    }

    pub async fn card(&self, id: &str) -> Result<Card, Error> {
        self.get(&["cards", id]).await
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

    pub async fn new_session(&self, input: &NewSession<'_>) -> Result<Session, Error> {
        self.post(&["sessions"], input).await
    }

    pub async fn stop(&self, session: &str, project: &str) -> Result<(), Error> {
        self.request(
            Method::POST,
            &["sessions", session, "stop"],
            Some(&json!({"project_id": project})),
        )
        .await?;
        Ok(())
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
}
