//! Antigravity (Google Gemini Code Assist) OAuth for Gemini providers.
//!
//! Modeled on the `opencode-antigravity-auth` plugin: PKCE authorization at
//! accounts.google.com with Antigravity's installed-app client credentials, a
//! local loopback redirect, token exchange at oauth2.googleapis.com, project
//! discovery through `v1internal:loadCodeAssist`, and refresh grants that keep
//! the `refresh_token|project_id` pair.
//!
//! Client identifiers and endpoints mirror the plugin's published constants;
//! they are public installed-app credentials, not secrets specific to Entropy.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ANTIGRAVITY_CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
const ANTIGRAVITY_CLIENT_SECRET: &str = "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";
const REDIRECT_URI: &str = "http://localhost:51121/oauth-callback";
const SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/cloud-platform",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
    "https://www.googleapis.com/auth/cclog",
    "https://www.googleapis.com/auth/experimentsandconfigs",
];
/// Endpoint order for request routing and project discovery, per the plugin.
pub const ENDPOINTS: &[&str] = &[
    "https://daily-cloudcode-pa.sandbox.googleapis.com",
    "https://autopush-cloudcode-pa.sandbox.googleapis.com",
    "https://cloudcode-pa.googleapis.com",
];
const LOAD_ENDPOINTS: &[&str] = &[
    "https://cloudcode-pa.googleapis.com",
    "https://daily-cloudcode-pa.sandbox.googleapis.com",
    "https://autopush-cloudcode-pa.sandbox.googleapis.com",
];
/// Antigravity does not always return a project (business/workspace accounts).
const DEFAULT_PROJECT_ID: &str = "rising-fact-p41fc";
const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AntigravityError {
    Network(String),
    Http(u16, String),
    MissingRefresh,
    Protocol(String),
}

impl std::fmt::Display for AntigravityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network(msg) => write!(f, "Antigravity request failed: {msg}"),
            Self::Http(status, body) => {
                write!(f, "Antigravity returned HTTP {status}: {body}")
            }
            Self::MissingRefresh => {
                write!(f, "Google did not return a refresh token; sign in again")
            }
            Self::Protocol(msg) => write!(f, "Antigravity protocol error: {msg}"),
        }
    }
}
impl std::error::Error for AntigravityError {}

fn client() -> Result<reqwest::blocking::Client, AntigravityError> {
    reqwest::blocking::Client::builder()
        .timeout(TIMEOUT)
        .user_agent("google-api-nodejs-client/9.15.1")
        .build()
        .map_err(|e| AntigravityError::Network(e.to_string()))
}

/// Antigravity request headers, mirroring the plugin's identity headers.
pub fn antigravity_headers(access_token: &str) -> Vec<(String, String)> {
    vec![
        (
            "Authorization".to_string(),
            format!("Bearer {access_token}"),
        ),
        (
            "User-Agent".to_string(),
            "antigravity/1.18.3 windows/amd64".to_string(),
        ),
        (
            "X-Goog-Api-Client".to_string(),
            "google-cloud-sdk vscode_cloudshelleditor/0.1".to_string(),
        ),
        (
            "Client-Metadata".to_string(),
            r#"{"ideType":"ANTIGRAVITY","platform":"WINDOWS","pluginType":"GEMINI"}"#.to_string(),
        ),
    ]
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthorizationStart {
    pub url: String,
    pub verifier: String,
    pub redirect_uri: String,
}

/// Build the PKCE authorization URL. The verifier comes back to
/// `exchange_code` with the authorization code; state binds them.
pub fn authorization_start(project_id: &str) -> AuthorizationStart {
    let verifier = pkce_verifier();
    let challenge = pkce_challenge(&verifier);
    let mut url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={ANTIGRAVITY_CLIENT_ID}&response_type=code&redirect_uri={REDIRECT_URI}&scope={}&code_challenge={challenge}&code_challenge_method=S256&access_type=offline&prompt=consent",
        SCOPES.join(" ")
    );
    if !project_id.trim().is_empty() {
        url.push_str(&format!(
            "&state={}",
            base64url(&json!({"verifier": verifier, "projectId": project_id}).to_string())
        ));
    } else {
        url.push_str(&format!(
            "&state={}",
            base64url(&json!({"verifier": verifier}).to_string())
        ));
    }
    AuthorizationStart {
        url,
        verifier,
        redirect_uri: REDIRECT_URI.to_string(),
    }
}

/// Exchange an authorization code for tokens, resolve the managed project,
/// and return the stored refresh pair `refresh_token|project_id`.
pub fn exchange_code(code: &str, state: &str) -> Result<AntigravitySession, AntigravityError> {
    let verifier = decode_state_verifier(state);
    let payload = token_request(json!({
        "client_id": ANTIGRAVITY_CLIENT_ID,
        "client_secret": ANTIGRAVITY_CLIENT_SECRET,
        "code": code,
        "grant_type": "authorization_code",
        "redirect_uri": REDIRECT_URI,
        "code_verifier": verifier,
    }))?;
    let refresh_token = payload["refresh_token"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or(AntigravityError::MissingRefresh)?;
    let access_token = payload["access_token"].as_str().unwrap_or("").to_string();
    let expires_in = payload["expires_in"].as_u64().unwrap_or(3600);
    let email = userinfo_email(&access_token);
    let mut project_id = decode_state_project(state);
    if project_id.trim().is_empty() {
        project_id = discover_project(&access_token);
    }
    Ok(AntigravitySession {
        access_token,
        refresh_pair: format!("{refresh_token}|{project_id}"),
        project_id,
        email,
        expires_at: expires_at(expires_in),
    })
}

/// Refresh an access token from a stored `refresh_token|project_id` pair.
pub fn refresh(refresh_pair: &str) -> Result<AntigravitySession, AntigravityError> {
    let (refresh_token, stored_project) = split_pair(refresh_pair);
    if refresh_token.trim().is_empty() {
        return Err(AntigravityError::MissingRefresh);
    }
    let payload = token_request(json!({
        "client_id": ANTIGRAVITY_CLIENT_ID,
        "client_secret": ANTIGRAVITY_CLIENT_SECRET,
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
    }))?;
    let access_token = payload["access_token"].as_str().unwrap_or("").to_string();
    let expires_in = payload["expires_in"].as_u64().unwrap_or(3600);
    // Google may rotate the refresh token; keep the old one when absent.
    let refresh_token = payload["refresh_token"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(refresh_token)
        .to_string();
    let mut project_id = stored_project;
    if project_id.trim().is_empty() {
        project_id = discover_project(&access_token);
    }
    Ok(AntigravitySession {
        access_token,
        refresh_pair: format!("{refresh_token}|{project_id}"),
        project_id,
        email: String::new(),
        expires_at: expires_at(expires_in),
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AntigravitySession {
    pub access_token: String,
    /// `refresh_token|project_id`, the plugin's storage format.
    pub refresh_pair: String,
    pub project_id: String,
    pub email: String,
    pub expires_at: i64,
}

fn token_request(body: Value) -> Result<Value, AntigravityError> {
    let response = client()?
        .post("https://oauth2.googleapis.com/token")
        .header(
            "Content-Type",
            "application/x-www-form-urlencoded;charset=UTF-8",
        )
        .body(form_encode(&body))
        .send()
        .map_err(|e| AntigravityError::Network(e.to_string()))?;
    let status = response.status().as_u16();
    let text = response
        .text()
        .map_err(|e| AntigravityError::Network(e.to_string()))?;
    if !(200..300).contains(&status) {
        return Err(AntigravityError::Http(
            status,
            crate::traces::TraceStore::redact(&text)
                .chars()
                .take(300)
                .collect(),
        ));
    }
    serde_json::from_str(&text).map_err(|e| AntigravityError::Protocol(e.to_string()))
}

fn form_encode(value: &Value) -> String {
    let mut pairs: Vec<String> = Vec::new();
    if let Some(map) = value.as_object() {
        for (key, item) in map {
            pairs.push(format!(
                "{key}={}",
                url_encode(item.as_str().unwrap_or(&item.to_string()))
            ));
        }
    }
    pairs.join("&")
}

fn url_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn userinfo_email(access_token: &str) -> String {
    client()
        .and_then(|client| {
            client
                .get("https://www.googleapis.com/oauth2/v1/userinfo?alt=json")
                .bearer_auth(access_token)
                .send()
                .map_err(|err| AntigravityError::Network(err.to_string()))
        })
        .and_then(|response| {
            let status = response.status().as_u16();
            response
                .text()
                .map_err(|err| AntigravityError::Network(err.to_string()))
                .map(|body| {
                    if (200..300).contains(&status) {
                        serde_json::from_str::<Value>(&body)
                            .ok()
                            .and_then(|parsed| parsed["email"].as_str().map(str::to_string))
                            .unwrap_or_default()
                    } else {
                        String::new()
                    }
                })
        })
        .unwrap_or_default()
}

/// Resolve the managed Cloud Code Assist project. Prod first, then fallbacks;
/// a workspace account without a project falls back to the default id.
pub fn discover_project(access_token: &str) -> String {
    let metadata = json!({
        "metadata": {
            "ideType": "ANTIGRAVITY",
            "platform": "WINDOWS",
            "pluginType": "GEMINI",
        }
    });
    for base in LOAD_ENDPOINTS {
        let url = format!("{base}/v1internal:loadCodeAssist");
        let outcome = client().and_then(|client| {
            let mut request = client.post(&url).json(&metadata);
            for (name, value) in antigravity_headers(access_token) {
                request = request.header(name, value);
            }
            request
                .send()
                .map_err(|err| AntigravityError::Network(err.to_string()))
        });
        if let Ok(response) = outcome {
            let ok = response.status().is_success();
            if let Ok(body) = response.text() {
                if ok {
                    if let Ok(parsed) = serde_json::from_str::<Value>(&body) {
                        if let Some(id) = parsed["cloudaicompanionProject"].as_str() {
                            if !id.trim().is_empty() {
                                return id.to_string();
                            }
                        }
                        if let Some(id) = parsed["cloudaicompanionProject"]["id"].as_str() {
                            if !id.trim().is_empty() {
                                return id.to_string();
                            }
                        }
                    }
                }
            }
        }
    }
    DEFAULT_PROJECT_ID.to_string()
}

fn split_pair(pair: &str) -> (&str, String) {
    match pair.split_once('|') {
        Some((token, project)) => (token, project.to_string()),
        None => (pair, String::new()),
    }
}

fn decode_state_verifier(state: &str) -> String {
    decode_state(state)
        .get("verifier")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn decode_state_project(state: &str) -> String {
    decode_state(state)
        .get("projectId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn decode_state(state: &str) -> Value {
    // URL-safe base64 with padding tolerance, same as the plugin.
    let normalized = state.replace('-', "+").replace('_', "/");
    let padded = {
        let remainder = normalized.len() % 4;
        if remainder == 0 {
            normalized.clone()
        } else {
            format!("{normalized}{}", "=".repeat(4 - remainder))
        }
    };
    #[derive(serde::Deserialize)]
    struct StateShape {
        #[serde(default)]
        verifier: String,
        #[serde(default)]
        #[allow(dead_code)]
        project_id: Option<String>,
    }
    // The state payload uses camelCase keys.
    #[derive(serde::Deserialize)]
    struct CamelShape {
        #[serde(default)]
        verifier: String,
        #[serde(default)]
        #[allow(dead_code)]
        project_id: Option<String>,
        #[serde(default, rename = "projectId")]
        project_id_camel: Option<String>,
    }
    if let Ok(camel) = serde_json::from_str::<CamelShape>(&base64_decode(&padded)) {
        if !camel.verifier.is_empty() {
            return json!({
                "verifier": camel.verifier,
                "projectId": camel.project_id_camel.clone().unwrap_or_default()
            });
        }
    }
    match serde_json::from_str::<StateShape>(&base64_decode(&padded)) {
        Ok(shape) => {
            json!({"verifier": shape.verifier, "projectId": shape.project_id.unwrap_or_default()})
        }
        Err(_) => json!({"verifier": "", "projectId": ""}),
    }
}

fn base64url(text: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text.as_bytes())
}

fn base64_decode(text: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text.trim_end_matches('='))
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_default()
}

fn pkce_verifier() -> String {
    let random: [u8; 32] = rand_bytes();
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random)
}

fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

fn rand_bytes() -> [u8; 32] {
    // /dev/urandom via std: read from the OS RNG without adding a dep.
    let mut bytes = [0u8; 32];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = file.read_exact(&mut bytes);
    } else {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let mut state = now.as_nanos() as u64;
        for byte in bytes.iter_mut() {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            *byte = (state >> 33) as u8;
        }
    }
    bytes
}

fn expires_at(expires_in: u64) -> i64 {
    (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        + expires_in) as i64
}
