//! Vendor OAuth wire formats. Never include a request, response body or URL
//! from a token exchange in an error (even when it looks redacted).
use super::spec::{
    Flow, Spec, Vendor, CODEX_POLL, CODEX_REDIRECT, CODE_ASSIST_LOAD, COPILOT_TOKEN,
};
use super::{ClientRegistration, Error};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use reqwest::blocking::{Client, RequestBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use url::Url;

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const DEFAULT_DEVICE_LIFETIME: u64 = 900;

#[derive(Default)]
pub(crate) struct Transport {
    pub(super) mock_origin: OnceLock<Url>,
    device_id: OnceLock<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Tokens {
    pub(crate) access: String,
    pub(crate) refresh: Option<String>,
    pub(crate) expires_at: Option<i64>,
}

impl Tokens {
    pub(crate) fn should_refresh(&self) -> bool {
        self.expires_at
            .is_some_and(|expires| expires <= now() + if self.refresh.is_some() { 60 } else { 0 })
    }

    pub(crate) fn absent_from(&self, value: &str) -> bool {
        [Some(self.access.as_str()), self.refresh.as_deref()]
            .into_iter()
            .flatten()
            .filter(|credential| !credential.is_empty())
            .all(|credential| !value.contains(credential))
    }
}

pub(super) struct Device {
    code: String,
    pub user_code: String,
    pub verification: Url,
    pub deadline: Instant,
    pub interval: Duration,
}

pub(super) enum Poll {
    Pending,
    SlowDown,
    Tokens(Tokens),
}

impl Transport {
    pub(crate) fn request(
        &self,
        method: reqwest::Method,
        url: &str,
    ) -> Result<RequestBuilder, Error> {
        self.request_with_timeout(method, url, Duration::from_secs(12))
    }

    /// Like [`Transport::request`], but the caller supplies the whole-request
    /// timeout: model discovery on a provider whose operator set
    /// `request_timeout_secs` uses that value instead of the fixed 12 s.
    pub(crate) fn request_with_timeout(
        &self,
        method: reqwest::Method,
        url: &str,
        timeout: Duration,
    ) -> Result<RequestBuilder, Error> {
        let mut url = Url::parse(url).map_err(|_| Error::Protocol)?;
        if let Some(mock) = self.mock_origin.get() {
            let mut remapped = mock.clone();
            remapped.set_path(url.path());
            remapped.set_query(url.query());
            url = remapped;
        }
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .user_agent("Entropy")
            .build()
            .map_err(|_| Error::Network)?;
        Ok(client
            .request(method, url)
            .header("Accept", "application/json"))
    }

    fn post(
        &self,
        spec: Spec,
        registration: &ClientRegistration,
        url: &str,
        body: &Value,
        as_json: bool,
    ) -> Result<(u16, Value), Error> {
        let url = match registration.tenant.as_ref() {
            Some(tenant) => url.replace("{tenant}", tenant),
            None => url.to_string(),
        };
        let mut request = self.request(reqwest::Method::POST, &url)?;
        if spec.vendor == Vendor::Hf {
            if let Some(secret) = &registration.client_secret {
                request = request.basic_auth(&registration.client_id, Some(secret));
            }
        }
        if spec.vendor == Vendor::Kimi {
            request = request
                .header("X-Msh-Platform", "kimi_cli")
                .header("X-Msh-Device-Id", self.device_id.get_or_init(random));
        }
        if as_json {
            request = request.json(body);
        } else {
            let mut encoded = url::form_urlencoded::Serializer::new(String::new());
            for (name, value) in body.as_object().ok_or(Error::Protocol)? {
                encoded.append_pair(name, value.as_str().ok_or(Error::Protocol)?);
            }
            request = request
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(encoded.finish());
        }
        response(request)
    }

    pub(super) fn device(
        &self,
        spec: Spec,
        registration: &ClientRegistration,
    ) -> Result<Device, Error> {
        let Flow::Device { start, verify } = spec.flow else {
            return Err(Error::Protocol);
        };
        let mut body = json!({"client_id": registration.client_id});
        if !spec.scope.is_empty() {
            body["scope"] = json!(spec.scope);
        }
        let (status, result) = self.post(
            spec,
            registration,
            start,
            &body,
            matches!(spec.vendor, Vendor::Codex | Vendor::Copilot),
        )?;
        success(status, &result)?;
        let codex = spec.vendor == Vendor::Codex;
        let code = field(
            &result,
            if codex {
                "device_auth_id"
            } else {
                "device_code"
            },
        )?;
        let user_code = field(&result, "user_code").or_else(|_| field(&result, "usercode"))?;
        let link = [
            "verification_uri",
            "verification_url",
            "verification_uri_complete",
        ]
        .iter()
        .find_map(|key| result[*key].as_str().filter(|s| !s.is_empty()))
        .unwrap_or(verify);
        let mut verification = browser_url(link)?;
        if spec.vendor == Vendor::Qwen {
            verification = browser_url(verify)?;
            verification
                .query_pairs_mut()
                .append_pair("user_code", user_code)
                .append_pair("client", "qwen-code")
                .append_pair("entry", "qwen_code")
                .append_pair("paywallScene", "cli");
        }
        if user_code == code
            || verification.as_str().contains(code)
            || verification
                .query_pairs()
                .any(|(name, value)| name == "device_code" || value.contains(code))
        {
            return Err(Error::Protocol);
        }
        if self.mock_origin.get().is_none()
            && (verification.scheme() != "https"
                || !verification_host(spec.vendor, verification.host_str().unwrap_or_default()))
        {
            return Err(Error::Protocol);
        }
        let expires = number(&result["expires_in"]).unwrap_or(DEFAULT_DEVICE_LIFETIME);
        let interval = number(&result["interval"]).unwrap_or(5).max(1);
        Ok(Device {
            code: code.into(),
            user_code: user_code.into(),
            verification,
            deadline: Instant::now() + Duration::from_secs(expires.min(DEFAULT_DEVICE_LIFETIME)),
            interval: Duration::from_secs(interval.min(DEFAULT_DEVICE_LIFETIME)),
        })
    }

    pub(super) fn poll(
        &self,
        spec: Spec,
        registration: &ClientRegistration,
        device: &Device,
    ) -> Result<Poll, Error> {
        let mut body = json!({
            "grant_type": DEVICE_GRANT,
            "client_id": registration.client_id,
            "device_code": device.code,
        });
        let codex = spec.vendor == Vendor::Codex;
        if codex {
            body = json!({"device_auth_id": device.code, "user_code": device.user_code});
        }
        let url = if codex { CODEX_POLL } else { spec.token };
        let (status, result) = self.post(
            spec,
            registration,
            url,
            &body,
            codex || spec.vendor == Vendor::Copilot,
        )?;
        match result["error"].as_str().unwrap_or("") {
            "authorization_pending" => return Ok(Poll::Pending),
            "slow_down" => return Ok(Poll::SlowDown),
            "" if codex && matches!(status, 403 | 404) => return Ok(Poll::Pending),
            "" if status == 429 => return Ok(Poll::SlowDown),
            _ => success(status, &result)?,
        }
        if codex {
            return self
                .exchange(
                    spec,
                    registration,
                    CODEX_REDIRECT,
                    field(&result, "authorization_code")?,
                    field(&result, "code_verifier")?,
                    "",
                )
                .map(Poll::Tokens);
        }
        if spec.vendor == Vendor::Copilot {
            return self
                .copilot(field(&result, "access_token")?)
                .map(Poll::Tokens);
        }
        tokens(spec, &result, None).map(Poll::Tokens)
    }

    pub(super) fn exchange(
        &self,
        spec: Spec,
        registration: &ClientRegistration,
        redirect: &str,
        code: &str,
        verifier: &str,
        state: &str,
    ) -> Result<Tokens, Error> {
        let mut body = json!({
            "grant_type": "authorization_code", "code": code,
            "redirect_uri": redirect, "client_id": registration.client_id, "code_verifier": verifier,
        });
        if let Some(secret) = &registration.client_secret {
            body["client_secret"] = json!(secret);
        }
        match spec.vendor {
            Vendor::Claude => body["state"] = json!(state),
            Vendor::Router => {
                body = json!({
                    "code": code, "code_verifier": verifier, "code_challenge_method": "S256",
                })
            }
            _ => {}
        }
        let (status, result) = self.post(
            spec,
            registration,
            spec.token,
            &body,
            matches!(spec.vendor, Vendor::Claude | Vendor::Router),
        )?;
        success(status, &result)?;
        tokens(spec, &result, None)
    }

    pub(crate) fn refresh(
        &self,
        spec: Spec,
        registration: &ClientRegistration,
        prior: &Tokens,
    ) -> Result<Tokens, Error> {
        let refresh = prior.refresh.as_deref().ok_or(Error::Expired)?;
        if spec.vendor == Vendor::Copilot {
            return self.copilot(refresh);
        }
        let mut body = json!({
            "grant_type": "refresh_token", "refresh_token": refresh, "client_id": registration.client_id,
        });
        if let Some(secret) = &registration.client_secret {
            if spec.vendor != Vendor::Hf {
                body["client_secret"] = json!(secret);
            }
        }
        let (status, result) = self.post(
            spec,
            registration,
            spec.token,
            &body,
            matches!(spec.vendor, Vendor::Claude | Vendor::Codex),
        )?;
        if status != 429 && status < 500 && refused_grant(&result) {
            return Err(Error::Expired);
        }
        success(status, &result)?;
        tokens(spec, &result, Some(refresh))
    }

    fn copilot(&self, grant: &str) -> Result<Tokens, Error> {
        let (status, result) = response(
            self.request(reqwest::Method::GET, COPILOT_TOKEN)?
                .bearer_auth(grant),
        )?;
        success(status, &result)?;
        let expires_at = result["expires_at"]
            .as_i64()
            .filter(|expiry| *expiry > now())
            .ok_or(Error::Protocol)?;
        Ok(Tokens {
            access: field(&result, "token")?.into(),
            refresh: Some(grant.into()),
            expires_at: Some(expires_at),
        })
    }

    pub(super) fn code_assist_project(
        &self,
        access: &str,
        project: Option<&str>,
        active: &dyn Fn() -> bool,
    ) -> Result<String, Error> {
        const ROOT: &str = "https://cloudcode-pa.googleapis.com/v1internal";
        let metadata = json!({"ideType":"IDE_UNSPECIFIED","platform":"PLATFORM_UNSPECIFIED","pluginType":"GEMINI"});
        let mut body = json!({"metadata":metadata});
        if let Some(project) = project {
            body["cloudaicompanionProject"] = json!(project);
            body["metadata"]["duetProject"] = json!(project);
        }
        let (status, value) = response(
            self.request(reqwest::Method::POST, CODE_ASSIST_LOAD)?
                .bearer_auth(access)
                .json(&body),
        )?;
        success(status, &value)?;
        let validate = |project| {
            super::label(
                Some(project),
                63,
                "The provider returned an invalid Code Assist project ID.",
            )
            .map(str::to_string)
        };
        if let Ok(name) = field(&value, "cloudaicompanionProject")
            .or_else(|_| field(&value["cloudaicompanionProject"], "id"))
        {
            return validate(name);
        }
        if value["currentTier"].is_object() {
            if let Some(project) = project {
                return validate(project);
            }
        } else if let Some(tier) = value["allowedTiers"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|tier| tier["isDefault"] == true)
            .and_then(|tier| tier["id"].as_str())
        {
            body["tierId"] = json!(tier);
            if tier == "free-tier" {
                body = json!({"tierId":tier, "metadata":metadata});
            }
            // A cancel during onboarding stops every follow-up request: the
            // probe before the POST and the checks around each poll below.
            if !active() {
                return Err(Error::Cancelled);
            }
            let (status, mut result) = response(
                self.request(reqwest::Method::POST, &format!("{ROOT}:onboardUser"))?
                    .bearer_auth(access)
                    .json(&body),
            )?;
            success(status, &result)?;
            for _ in 0..6 {
                if result["done"] == true {
                    break;
                }
                let name = field(&result, "name")?;
                let operation = name.strip_prefix("operations/").ok_or(Error::Protocol)?;
                if operation.is_empty()
                    || !operation
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                {
                    return Err(Error::Protocol);
                }
                if !active() {
                    return Err(Error::Cancelled);
                }
                std::thread::sleep(Duration::from_secs(5));
                if !active() {
                    return Err(Error::Cancelled);
                }
                let (status, next) = response(
                    self.request(reqwest::Method::GET, &format!("{ROOT}/{name}"))?
                        .bearer_auth(access),
                )?;
                success(status, &next)?;
                result = next;
            }
            if result["done"] == true && result["error"].is_null() {
                if let Ok(project) = field(&result["response"]["cloudaicompanionProject"], "id") {
                    return validate(project);
                }
                if let Some(project) = project {
                    return validate(project);
                }
            }
        }
        Err(Error::Input("Code Assist did not return a project. Check your Code Assist account or enter your Google Cloud project."))
    }

    pub(super) fn revoke(
        &self,
        spec: Spec,
        registration: &ClientRegistration,
        tokens: &Tokens,
    ) -> Result<bool, Error> {
        let Some(url) = spec.revoke else {
            return Ok(false);
        };
        let token = tokens.refresh.as_deref().unwrap_or(&tokens.access);
        let codex = spec.vendor == Vendor::Codex;
        let body = if codex || spec.vendor == Vendor::Qwen {
            json!({"token": token, "client_id": registration.client_id,
                "token_type_hint": if tokens.refresh.is_some() { "refresh_token" } else { "access_token" }})
        } else {
            json!({"token": token})
        };
        let (status, _) = self.post(spec, registration, url, &body, codex)?;
        if !(200..300).contains(&status) {
            return Err(Error::Rejected);
        }
        Ok(true)
    }
}

fn response(request: RequestBuilder) -> Result<(u16, Value), Error> {
    let response = request.send().map_err(|_| Error::Network)?;
    let status = response.status().as_u16();
    let mut bytes = Vec::new();
    response
        .take(128 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Network)?;
    if bytes.len() > 128 * 1024 {
        return Err(Error::Protocol);
    }
    Ok((status, serde_json::from_slice(&bytes).unwrap_or_default()))
}

/// The codes a vendor uses to say that a refresh token is no longer valid.
fn refused_grant(body: &Value) -> bool {
    let code = body["error"]
        .as_str()
        .or_else(|| body["error"]["code"].as_str())
        .or_else(|| body["code"].as_str());
    matches!(
        code,
        Some(
            "invalid_grant"
                | "invalid_token"
                | "bad_refresh_token"
                | "refresh_token_expired"
                | "refresh_token_reused"
                | "refresh_token_invalidated"
        )
    )
}

fn success(status: u16, body: &Value) -> Result<(), Error> {
    if status == 429 || status >= 500 {
        return Err(Error::Network);
    }
    match body["error"].as_str().unwrap_or("") {
        "expired_token" | "device_code_expired" => Err(Error::Expired),
        "access_denied" | "authorization_declined" => Err(Error::Denied),
        "" if (200..300).contains(&status) => Ok(()),
        "" if status == 401 => Err(Error::Expired),
        _ => Err(Error::Rejected),
    }
}

fn tokens(spec: Spec, body: &Value, previous: Option<&str>) -> Result<Tokens, Error> {
    let access = field(
        body,
        if spec.vendor == Vendor::Router {
            "key"
        } else {
            "access_token"
        },
    )?;
    let expiry = number(&body["expires_in"])
        .map(|seconds| now() + seconds.min(86400 * 365) as i64)
        .or_else(|| {
            (spec.vendor == Vendor::Codex)
                .then(|| jwt(access)["exp"].as_i64())
                .flatten()
        });
    Ok(Tokens {
        access: access.into(),
        refresh: field(body, "refresh_token")
            .ok()
            .or(previous)
            .map(str::to_string),
        expires_at: expiry.or_else(|| (spec.vendor != Vendor::Router).then(|| now() + 3600)),
    })
}

pub(super) fn browser_url(text: &str) -> Result<Url, Error> {
    let url = Url::parse(text).map_err(|_| Error::Protocol)?;
    if url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.scheme(), "http" | "https")
    {
        return Err(Error::Protocol);
    }
    Ok(url)
}

fn verification_host(vendor: Vendor, host: &str) -> bool {
    match vendor {
        Vendor::Hf => host == "huggingface.co",
        Vendor::Entra => matches!(
            host,
            "microsoft.com" | "www.microsoft.com" | "login.microsoftonline.com"
        ),
        Vendor::Codex => host == "auth.openai.com",
        Vendor::Copilot => host == "github.com",
        Vendor::Qwen => matches!(host, "chat.qwen.ai" | "qwen.ai"),
        Vendor::Kimi => matches!(host, "kimi.com" | "www.kimi.com" | "auth.kimi.com"),
        _ => false,
    }
}

pub(super) fn random() -> String {
    // Two OS-backed UUIDv4 values give 244 bits, with no predictable fallback.
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

pub(super) fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

pub(crate) fn jwt(access: &str) -> Value {
    access
        .split('.')
        .nth(1)
        .and_then(|part| URL_SAFE_NO_PAD.decode(part).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str, Error> {
    value[name]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 32_768 && !s.bytes().any(|b| b.is_ascii_control()))
        .ok_or(Error::Protocol)
}
