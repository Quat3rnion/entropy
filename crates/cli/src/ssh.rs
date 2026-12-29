//! Authenticated SSH profile management against a running controller.
//!
//! Every command talks HTTP to the controller only: no local state is opened
//! and no private key material or password is ever a CLI argument. Sign-in
//! is mandatory: with neither `ENTROPY_TOKEN` nor `ENTROPY_SESSION_COOKIE`
//! the CLI refuses before opening a connection. The credential header is
//! marked sensitive, and error output redacts any credential text the
//! controller may reflect. Agent identities are selected by `SHA256:`
//! fingerprint and resolved against the controller agent-keys listing; no
//! key material is ever typed by hand.

use reqwest::{header, Method, Url};
use serde_json::{json, Value};
use std::time::Duration;

/// The controller client, base URL and the live credential values kept for
/// redaction. Sign-in is required: without credentials the call is refused
/// before any connection is opened.
fn connect() -> Result<(reqwest::Client, String, Vec<String>), String> {
    let raw = std::env::var("ENTROPY_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".to_string());
    let base = Url::parse(&raw).map_err(|_| "invalid ENTROPY_URL".to_string())?;
    if !matches!(base.scheme(), "http" | "https") || base.host_str().is_none() {
        return Err("invalid ENTROPY_URL".to_string());
    }
    let mut headers = header::HeaderMap::new();
    let token = std::env::var("ENTROPY_TOKEN")
        .ok()
        .filter(|value| !value.is_empty());
    let cookie = std::env::var("ENTROPY_SESSION_COOKIE")
        .ok()
        .filter(|value| !value.is_empty());
    let mut secrets = Vec::new();
    let auth = match (&token, &cookie) {
        (Some(token), _) => {
            secrets.push(token.clone());
            Some((header::AUTHORIZATION, format!("Bearer {token}")))
        }
        (None, Some(cookie)) => {
            secrets.push(cookie.clone());
            Some((header::COOKIE, format!("entropy_session={cookie}")))
        }
        (None, None) => None,
    };
    let Some((name, value)) = auth else {
        return Err("sign-in required: set ENTROPY_TOKEN or ENTROPY_SESSION_COOKIE".to_string());
    };
    let mut value = header::HeaderValue::from_str(&value)
        .map_err(|_| "invalid credential header".to_string())?;
    value.set_sensitive(true);
    headers.insert(name, value);
    let http = reqwest::Client::builder()
        .default_headers(headers)
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "could not build the controller client".to_string())?;
    Ok((
        http,
        base.as_str().trim_end_matches('/').to_string(),
        secrets,
    ))
}

/// One request to the controller API. Failure reports the HTTP status and the
/// response body with every known credential value redacted.
async fn request(
    http: &reqwest::Client,
    base: &str,
    secrets: &[String],
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Result<Value, String> {
    let url = format!("{base}{path}");
    let mut req = http.request(method, &url).timeout(Duration::from_secs(30));
    if let Some(body) = body {
        req = req.json(&body);
    }
    let response = req
        .send()
        .await
        .map_err(|_| "controller request failed".to_string())?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|_| "unreadable controller response".to_string())?;
    if !status.is_success() {
        let mut trimmed = text.trim().to_string();
        for secret in secrets {
            if !secret.is_empty() {
                trimmed = trimmed.replace(secret, "[redacted]");
            }
        }
        return Err(if trimmed.is_empty() {
            format!("controller returned HTTP {status}")
        } else {
            format!("controller returned HTTP {status}: {trimmed}")
        });
    }
    serde_json::from_str(&text).map_err(|_| "invalid controller response".to_string())
}

fn segment(value: &str) -> Result<String, String> {
    if value.is_empty() || value.contains(['/', '\\', '?', '#']) || matches!(value, "." | "..") {
        return Err(format!("invalid path value: {value}"));
    }
    Ok(value.to_string())
}

/// GET /api/ssh/profiles?project=... The project filter is required by the
/// controller; an empty value is refused locally.
pub async fn list_profiles(project: &str) -> Result<Value, String> {
    if project.is_empty() {
        return Err("--project is required".to_string());
    }
    let (http, base, secrets) = connect()?;
    let path = format!("/api/ssh/profiles?project={}", urlencode(project));
    request(&http, &base, &secrets, Method::GET, &path, None).await
}

/// Operator input for one profile enrollment; mirrors the controller
/// `NewProfile` fields exactly. `key_refs` and `agent_key_fingerprints`
/// together must select at least one identity.
pub struct NewProfileArgs<'a> {
    pub project: &'a str,
    pub name: &'a str,
    pub alias: &'a str,
    pub address: &'a str,
    pub user: &'a str,
    pub port: u16,
    pub key_refs: &'a [String],
    pub agent_key_fingerprints: &'a [String],
    pub jump: Option<&'a str>,
}

/// POST /api/ssh/profiles with exactly the controller `NewProfile` fields.
/// Agent fingerprints are resolved against GET /api/ssh/agent-keys so only
/// the fingerprint is ever supplied by hand.
pub async fn new_profile(args: &NewProfileArgs<'_>) -> Result<Value, String> {
    if args.key_refs.is_empty() && args.agent_key_fingerprints.is_empty() {
        return Err("select at least one --key-ref or --agent-key".to_string());
    }
    let (http, base, secrets) = connect()?;
    let mut agent_keys = Vec::new();
    if !args.agent_key_fingerprints.is_empty() {
        let listed = request(
            &http,
            &base,
            &secrets,
            Method::GET,
            "/api/ssh/agent-keys",
            None,
        )
        .await?;
        let listed = listed
            .as_array()
            .ok_or("invalid agent key listing")?
            .clone();
        let mut seen = std::collections::BTreeSet::new();
        for fingerprint in args.agent_key_fingerprints {
            if !seen.insert(fingerprint.as_str()) {
                return Err(format!("duplicate agent identity {fingerprint}"));
            }
            let key = listed
                .iter()
                .find(|key| {
                    key.get("key_ref").and_then(Value::as_str) == Some(fingerprint.as_str())
                })
                .ok_or_else(|| {
                    format!(
                        "agent identity {fingerprint} is not loaded in the controller SSH agent"
                    )
                })?;
            agent_keys.push(json!({
                "key_ref": key["key_ref"],
                "public_key": key["public_key"],
            }));
        }
    }
    let mut body = json!({
        "project_id": args.project,
        "name": args.name,
        "alias": args.alias,
        "address": args.address,
        "user": args.user,
        "port": args.port,
        "key_refs": args.key_refs,
        "agent_keys": agent_keys,
    });
    if let Some(jump) = args.jump {
        body["jump"] = json!(jump);
    }
    request(
        &http,
        &base,
        &secrets,
        Method::POST,
        "/api/ssh/profiles",
        Some(body),
    )
    .await
}

/// POST /api/ssh/profiles/{id}/scan: records the candidate host key the
/// controller observed. The body carries only the project binding.
pub async fn scan(project: &str, profile: &str) -> Result<Value, String> {
    let profile = segment(profile)?;
    let (http, base, secrets) = connect()?;
    request(
        &http,
        &base,
        &secrets,
        Method::POST,
        &format!("/api/ssh/profiles/{profile}/scan"),
        Some(json!({"project": project})),
    )
    .await
}

/// POST /api/ssh/profiles/{id}/confirm with the exact scanned fingerprint.
/// The fingerprint must be an explicit `SHA256:` value; there is no default
/// and nothing is confirmed implicitly.
pub async fn confirm(project: &str, profile: &str, fingerprint: &str) -> Result<Value, String> {
    if !fingerprint.starts_with("SHA256:") || fingerprint.trim().len() <= "SHA256:".len() {
        return Err("confirm requires the exact SHA256: fingerprint from the scan".to_string());
    }
    let profile = segment(profile)?;
    let (http, base, secrets) = connect()?;
    request(
        &http,
        &base,
        &secrets,
        Method::POST,
        &format!("/api/ssh/profiles/{profile}/confirm"),
        Some(json!({"project": project, "fingerprint": fingerprint})),
    )
    .await
}

/// POST /api/ssh/keys/generate: a dedicated controller-managed key pair.
/// The route takes no body.
pub async fn generate_key() -> Result<Value, String> {
    let (http, base, secrets) = connect()?;
    request(
        &http,
        &base,
        &secrets,
        Method::POST,
        "/api/ssh/keys/generate",
        None,
    )
    .await
}

/// GET /api/ssh/keys: installed controller key references.
pub async fn list_keys() -> Result<Value, String> {
    let (http, base, secrets) = connect()?;
    request(&http, &base, &secrets, Method::GET, "/api/ssh/keys", None).await
}

/// GET /api/ssh/agent-keys: identities of the trusted controller SSH agent,
/// fingerprint and public part only.
pub async fn list_agent_keys() -> Result<Value, String> {
    let (http, base, secrets) = connect()?;
    request(
        &http,
        &base,
        &secrets,
        Method::GET,
        "/api/ssh/agent-keys",
        None,
    )
    .await
}

/// POST /api/ssh/provision: install the helper on one profile's host.
/// Approval is explicit; there is no default and nothing is approved silently.
pub async fn provision(project: &str, profile: &str, approved: bool) -> Result<Value, String> {
    if !approved {
        return Err("provision requires explicit --approved".to_string());
    }
    let profile = segment(profile)?;
    let (http, base, secrets) = connect()?;
    request(
        &http,
        &base,
        &secrets,
        Method::POST,
        "/api/ssh/provision",
        Some(json!({
            "project": project,
            "profile_id": profile,
            "approved": true,
        })),
    )
    .await
}

/// POST /api/ssh/browse: list one directory of a profile's host. An empty
/// directory means the remote home.
pub async fn browse(project: &str, profile: &str, directory: &str) -> Result<Value, String> {
    let profile = segment(profile)?;
    let (http, base, secrets) = connect()?;
    request(
        &http,
        &base,
        &secrets,
        Method::POST,
        "/api/ssh/browse",
        Some(json!({
            "project": project,
            "profile_id": profile,
            "directory": directory,
        })),
    )
    .await
}

/// POST /api/ssh/checkout: create one remote checkout (clone or init) under
/// an existing remote parent. Approval is explicit; a clone needs a URL and
/// an init refuses one.
pub async fn checkout(
    project: &str,
    profile: &str,
    directory: &str,
    action: &str,
    name: &str,
    url: Option<&str>,
    approved: bool,
) -> Result<Value, String> {
    if !approved {
        return Err("checkout requires explicit --approved".to_string());
    }
    let profile = segment(profile)?;
    let (http, base, secrets) = connect()?;
    request(
        &http,
        &base,
        &secrets,
        Method::POST,
        "/api/ssh/checkout",
        Some(json!({
            "project": project,
            "profile_id": profile,
            "directory": directory,
            "action": action,
            "name": name,
            "url": url,
            "approved": true,
        })),
    )
    .await
}

/// POST /api/ssh/location: guarded checkout relocation or attachment. The
/// expected values guard against overriding a stale checkout; approval is
/// explicit and the expected SSH location is supplied as JSON.
pub async fn set_location(
    project: &str,
    profile: &str,
    directory: &str,
    expected_directory: Option<&str>,
    expected_ssh_location: &str,
    approved: bool,
) -> Result<Value, String> {
    if !approved {
        return Err("location requires explicit --approved".to_string());
    }
    let expected: Value = serde_json::from_str(expected_ssh_location)
        .map_err(|_| "invalid --expected-ssh-location JSON".to_string())?;
    let profile = segment(profile)?;
    let (http, base, secrets) = connect()?;
    request(
        &http,
        &base,
        &secrets,
        Method::POST,
        "/api/ssh/location",
        Some(json!({
            "project": project,
            "profile_id": profile,
            "directory": directory,
            "approved": true,
            "expected_directory": expected_directory,
            "expected_ssh_location": expected,
        })),
    )
    .await
}

fn urlencode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urlencode_percent_encodes_everything_outside_the_unreserved_set() {
        assert_eq!(urlencode("proj-1_a.b~c"), "proj-1_a.b~c");
        assert_eq!(urlencode("a b/c?d#e"), "a%20b%2Fc%3Fd%23e");
    }

    #[test]
    fn segments_reject_path_injection() {
        assert!(segment("sshprof-1").is_ok());
        assert!(segment("").is_err());
        assert!(segment("a/b").is_err());
        assert!(segment("..").is_err());
    }
}
