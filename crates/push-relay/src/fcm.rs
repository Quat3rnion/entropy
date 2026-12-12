//! Firebase Cloud Messaging (HTTP v1) transport for the push relay.
//!
//! Signs a short-lived RS256 assertion from a Firebase service account,
//! exchanges it for an OAuth access token scoped only to
//! `firebase.messaging`, then sends data-only targeted messages through the
//! FCM HTTP v1 API.
//!
//! Fixed rules baked into this module:
//! - The OAuth and FCM endpoints are constants; a `token_uri` in the service
//!   account file is ignored.
//! - The access token is cached until shortly before expiry and dropped when
//!   the send endpoint rejects it with 401.
//! - Only an actual `UNREGISTERED` error reason prunes a device token
//!   ([`DeliveryError::Unregistered`]); other client errors are permanent
//!   ([`DeliveryError::Rejected`]); transport failures, rate limits and
//!   server errors are [`DeliveryError::Retryable`].
//! - Errors never carry key material, assertions or access tokens.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
use serde::Deserialize;

use crate::{Delivery, DeliveryError};

/// Fixed Google OAuth2 token endpoint. The service account `token_uri` is ignored.
const OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

/// Base of the fixed FCM HTTP v1 send endpoint; the project id is appended.
const FCM_SEND_URL: &str = "https://fcm.googleapis.com/v1/projects/";

/// The only OAuth scope requested: firebase.messaging, nothing else.
const FCM_SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";

/// OAuth2 grant type for a signed service-account assertion.
const JWT_BEARER_GRANT: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

/// Upper bound for a single HTTP request (token fetch or send).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Never use a cached access token closer to expiry than this.
const TOKEN_EXPIRY_MARGIN: Duration = Duration::from_secs(60);

/// Lifetime of a signed assertion in seconds (Google's maximum).
const ASSERTION_TTL_SECS: u64 = 3600;

/// The subset of a Firebase service account file this transport reads.
#[derive(Deserialize)]
struct ServiceAccount {
    project_id: String,
    client_email: String,
    private_key: String,
}

/// The OAuth2 token-endpoint response fields this transport uses.
#[derive(Deserialize)]
struct AccessToken {
    access_token: String,
    expires_in: u64,
}

/// A cached access token with the instant at which it must be refreshed.
struct CachedToken {
    value: String,
    expires_at: std::time::Instant,
}

/// Sends data-only push messages to a single Firebase project through the
/// FCM HTTP v1 API.
pub struct Fcm {
    client: reqwest::blocking::Client,
    client_email: String,
    private_key: RsaKeyPair,
    token_url: String,
    send_url: String,
    cached_token: Mutex<Option<CachedToken>>,
}

impl Fcm {
    /// Build an adapter from a Firebase service account JSON document.
    ///
    /// Reads only `project_id`, `client_email` and `private_key`; the
    /// `token_uri` field is ignored so the endpoints stay fixed. The returned
    /// error never contains key material or any other secret.
    pub fn from_service_account(json: &[u8]) -> Result<Self, String> {
        let account: ServiceAccount =
            serde_json::from_slice(json).map_err(|_| "invalid service account JSON".to_string())?;
        if account.project_id.is_empty()
            || !account
                .project_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || account.client_email.trim().is_empty()
        {
            return Err("invalid service account identity".into());
        }
        let private_key = parse_private_key(&account.private_key)
            .ok_or_else(|| "private key is not valid PKCS#8 PEM".to_string())?;
        let client = reqwest::blocking::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|_| "could not build the HTTP client".to_string())?;
        Ok(Self {
            client,
            client_email: account.client_email,
            private_key,
            token_url: OAUTH_TOKEN_URL.to_string(),
            send_url: format!(
                "{FCM_SEND_URL}{project}/messages:send",
                project = account.project_id
            ),
            cached_token: Mutex::new(None),
        })
    }

    /// Return a valid access token, fetching and caching a new one when the
    /// cached token is absent or expires within [`TOKEN_EXPIRY_MARGIN`].
    fn access_token(&self) -> Result<String, DeliveryError> {
        {
            let cached = self.cached_token.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(token) = cached.as_ref() {
                if token.expires_at > std::time::Instant::now() {
                    return Ok(token.value.clone());
                }
            }
        }
        let assertion = self.signed_assertion()?;
        let body = format!(
            "grant_type={grant}&assertion={assertion}",
            grant = percent_encode(JWT_BEARER_GRANT),
        );
        let response = self
            .client
            .post(&self.token_url)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(body)
            .send()
            .map_err(|_| DeliveryError::Retryable)?;
        let status = response.status();
        if !status.is_success() {
            return Err(classify_token_failure(status.as_u16()));
        }
        let token: AccessToken = response.json().map_err(|_| DeliveryError::Retryable)?;
        if token.access_token.is_empty() || token.expires_in == 0 {
            return Err(DeliveryError::Retryable);
        }
        let ttl = Duration::from_secs(
            token
                .expires_in
                .min(3600)
                .saturating_sub(TOKEN_EXPIRY_MARGIN.as_secs()),
        );
        let value = token.access_token;
        *self.cached_token.lock().unwrap_or_else(|e| e.into_inner()) = Some(CachedToken {
            value: value.clone(),
            expires_at: std::time::Instant::now() + ttl,
        });
        Ok(value)
    }

    /// Build and RS256-sign the OAuth2 assertion: a JWT whose claims carry
    /// the service account as issuer, the firebase.messaging scope, and this
    /// transport's token endpoint as audience.
    fn signed_assertion(&self) -> Result<String, DeliveryError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        let header = serde_json::json!({"alg": "RS256", "typ": "JWT"});
        let claims = serde_json::json!({
            "iss": self.client_email,
            "scope": FCM_SCOPE,
            "aud": OAUTH_TOKEN_URL,
            "iat": now,
            "exp": now + ASSERTION_TTL_SECS,
        });
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string().as_bytes()),
            URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes()),
        );
        let mut signature = vec![0u8; self.private_key.public().modulus_len()];
        let rng = SystemRandom::new();
        self.private_key
            .sign(
                &RSA_PKCS1_SHA256,
                &rng,
                signing_input.as_bytes(),
                &mut signature,
            )
            .map_err(|_| DeliveryError::Rejected)?;
        Ok(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature)
        ))
    }
}

pub(crate) fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_:.".contains(&b))
}

impl Delivery for Fcm {
    fn send(&self, token: &str, data: &BTreeMap<String, String>) -> Result<(), DeliveryError> {
        if !valid_token(token) {
            return Err(DeliveryError::Rejected);
        }
        let access_token = self.access_token()?;
        let message = serde_json::json!({
            "message": {
                "token": token,
                "data": data,
            }
        });
        let response = self
            .client
            .post(&self.send_url)
            .bearer_auth(&access_token)
            .json(&message)
            .send()
            .map_err(|_| DeliveryError::Retryable)?;
        let status = response.status();
        if status.as_u16() == reqwest::StatusCode::UNAUTHORIZED.as_u16() {
            // The cached token was rejected: drop it so the next send fetches
            // a fresh one, and report this attempt as retryable.
            *self.cached_token.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return Err(DeliveryError::Retryable);
        }
        if status.is_success() {
            return Ok(());
        }
        let body: serde_json::Value = response.json().unwrap_or_default();
        Err(classify_send_failure(status.as_u16(), &body))
    }
}

/// Parse a PKCS#8 PEM private key (`-----BEGIN PRIVATE KEY-----`) into DER and
/// load it as an RSA key pair. Returns `None` for anything else; the caller
/// maps that to a secret-free error.
fn parse_private_key(pem: &str) -> Option<RsaKeyPair> {
    let trimmed = pem.trim_start();
    if !trimmed.starts_with("-----BEGIN PRIVATE KEY-----") {
        return None;
    }
    let mut base64_body = String::new();
    for line in trimmed.lines().skip(1) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("-----END") {
            break;
        }
        base64_body.push_str(line);
    }
    let der = STANDARD.decode(base64_body.as_bytes()).ok()?;
    RsaKeyPair::from_pkcs8(&der).ok()
}

/// Classify a failed send. Only a typed FCM `UNREGISTERED` on HTTP 404
/// marks the token for pruning; other 4xx responses are permanent rejections;
/// rate limits, server errors and anything unexpected are retryable.
fn classify_send_failure(status: u16, body: &serde_json::Value) -> DeliveryError {
    match status {
        408 | 429 => DeliveryError::Retryable,
        404 if is_unregistered(body) => DeliveryError::Unregistered,
        400..=499 => DeliveryError::Rejected,
        500..=599 => DeliveryError::Retryable,
        // 3xx and anything else: redirects are disabled on purpose, so a
        // redirect response means a misconfiguration, not a retry.
        _ => DeliveryError::Rejected,
    }
}

/// Classify a failed token fetch. Client errors (for example an invalid
/// assertion) are permanent; rate limits and server errors are retryable.
fn classify_token_failure(status: u16) -> DeliveryError {
    match status {
        408 | 429 => DeliveryError::Retryable,
        400..=499 => DeliveryError::Rejected,
        _ => DeliveryError::Retryable,
    }
}

/// FCM uses a typed detail to distinguish an unregistered device from
/// other missing resources. Message text alone never prunes a token.
fn is_unregistered(body: &serde_json::Value) -> bool {
    body.get("error")
        .and_then(|error| error.get("details"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|details| {
            details.iter().any(|detail| {
                detail.get("@type").and_then(serde_json::Value::as_str)
                    == Some("type.googleapis.com/google.firebase.fcm.v1.FcmError")
                    && detail.get("errorCode").and_then(serde_json::Value::as_str)
                        == Some("UNREGISTERED")
            })
        })
}

/// Percent-encode a string for an `application/x-www-form-urlencoded` body,
/// leaving only RFC 3986 unreserved characters intact.
fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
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
    // `send` is a trait method, so the trait must be in scope at the call
    // site. `Fcm` itself is reached through qualified `super::Fcm` paths.
    use crate::Delivery;

    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine as _;
    use serde_json::{json, Value};
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex as SyncMutex};

    // Generate one throwaway credential per test process. No key files or network.
    fn test_key_pem() -> &'static str {
        static KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        KEY.get_or_init(|| {
            let output = std::process::Command::new("openssl")
                .args([
                    "genpkey",
                    "-algorithm",
                    "RSA",
                    "-pkeyopt",
                    "rsa_keygen_bits:2048",
                ])
                .output()
                .expect("openssl is required for the FCM credential fixture");
            assert!(output.status.success(), "fixture key generation failed");
            String::from_utf8(output.stdout).expect("openssl emitted PEM")
        })
    }

    const TEST_PROJECT_ID: &str = "fixture-project";

    fn test_client_email() -> String {
        format!("relay-test@{TEST_PROJECT_ID}.iam.gserviceaccount.com")
    }

    fn service_account_json(project_id: &str) -> String {
        json!({
            "type": "service_account",
            "project_id": project_id,
            "private_key": test_key_pem(),
            "client_email": format!("relay-test@{project_id}.iam.gserviceaccount.com"),
            "token_uri": "https://example.invalid/token",
        })
        .to_string()
    }

    fn challenge_data() -> BTreeMap<String, String> {
        let mut data = BTreeMap::new();
        data.insert("kind".to_string(), "challenge".to_string());
        data.insert("pending_id".into(), "pending-1".into());
        data.insert("challenge".into(), "challenge-1".into());
        data.insert("nonce".to_string(), "opaque-wake-signal-7f3a9c".to_string());
        data
    }

    /// Assert a send succeeded, without requiring `Debug` on `DeliveryError`
    /// (the parent contract does not promise it).
    fn assert_ok(result: Result<(), crate::DeliveryError>, context: &str) {
        match result {
            Ok(()) => {}
            Err(_) => panic!("{context}: expected send to succeed"),
        }
    }

    /// Compare a send result against an expected variant without requiring
    /// `PartialEq` or `Debug` on `DeliveryError`, which the parent contract
    /// does not promise.
    fn assert_error(result: Result<(), crate::DeliveryError>, expected: crate::DeliveryError) {
        match result {
            Ok(()) => panic!("expected DeliveryError, got Ok(())"),
            Err(actual) => {
                let matches = match (&actual, expected) {
                    (crate::DeliveryError::Unregistered, crate::DeliveryError::Unregistered)
                    | (crate::DeliveryError::Retryable, crate::DeliveryError::Retryable)
                    | (crate::DeliveryError::Rejected, crate::DeliveryError::Rejected) => true,
                    _ => false,
                };
                assert!(matches, "unexpected DeliveryError variant");
            }
        }
    }

    // ------------------------------------------------------------------
    // Offline HTTP fixture: captures local OAuth and send requests.
    // ------------------------------------------------------------------

    #[derive(Clone)]
    struct Captured {
        method: String,
        path: String,
        content_type: Option<String>,
        authorization: Option<String>,
        body: String,
    }

    #[derive(Default)]
    struct FixtureState {
        token_requests: AtomicUsize,
        send_requests: AtomicUsize,
        token_request: SyncMutex<Option<Captured>>,
        send_log: SyncMutex<Vec<Captured>>,
        token_reply: SyncMutex<(u16, Value)>,
        send_reply: SyncMutex<(u16, Value)>,
    }

    struct Fixture {
        state: Arc<FixtureState>,
        base_url: String,
    }

    impl Fixture {
        fn new() -> Fixture {
            let state = Arc::new(FixtureState {
                token_reply: SyncMutex::new((
                    200,
                    json!({
                        "access_token": "fixture-access-token",
                        "expires_in": 3600,
                        "token_type": "Bearer",
                    }),
                )),
                send_reply: SyncMutex::new((
                    200,
                    json!({"name": "projects/fixture-project/messages/fixture-message-1"}),
                )),
                ..Default::default()
            });
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture listener");
            let port = listener.local_addr().expect("fixture port").port();
            let thread_state = Arc::clone(&state);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else {
                        continue;
                    };
                    let _ = handle_connection(&thread_state, &mut stream);
                }
            });
            Fixture {
                state,
                base_url: format!("http://127.0.0.1:{port}"),
            }
        }

        /// An adapter wired to this fixture: production code path, only the
        /// two endpoint fields point at the local server.
        fn adapter(&self) -> super::Fcm {
            let mut fcm =
                super::Fcm::from_service_account(service_account_json(TEST_PROJECT_ID).as_bytes())
                    .expect("fixture service account must be accepted");
            fcm.token_url = format!("{}/token", self.base_url);
            fcm.send_url = format!(
                "{}/v1/projects/{TEST_PROJECT_ID}/messages:send",
                self.base_url
            );
            fcm
        }

        fn program_send(&self, status: u16, body: Value) {
            *self
                .state
                .send_reply
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = (status, body);
        }

        fn program_token(&self, status: u16, body: Value) {
            *self
                .state
                .token_reply
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = (status, body);
        }
    }

    fn handle_connection(state: &Arc<FixtureState>, stream: &mut TcpStream) -> std::io::Result<()> {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if stream.read(&mut byte)? == 0 {
                return Ok(());
            }
            head.push(byte[0]);
        }
        let head_text = String::from_utf8_lossy(&head).into_owned();
        let mut lines = head_text.split("\r\n");
        let mut request_parts = lines.next().unwrap_or_default().split(' ');
        let method = request_parts.next().unwrap_or_default().to_string();
        let path = request_parts.next().unwrap_or_default().to_string();
        let mut content_type = None;
        let mut authorization = None;
        let mut content_length = 0usize;
        for line in lines {
            if line.is_empty() {
                break;
            }
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            match name.trim().to_ascii_lowercase().as_str() {
                "content-type" => content_type = Some(value.trim().to_string()),
                "authorization" => authorization = Some(value.trim().to_string()),
                "content-length" => content_length = value.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
        let mut body = vec![0u8; content_length];
        if content_length > 0 {
            stream.read_exact(&mut body)?;
        }
        let captured = Captured {
            method,
            path,
            content_type,
            authorization,
            body: String::from_utf8_lossy(&body).into_owned(),
        };

        let (status, reply_body) = if captured.path == "/token" {
            state.token_requests.fetch_add(1, Ordering::SeqCst);
            *state
                .token_request
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(captured);
            state
                .token_reply
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        } else if captured.path.ends_with("/messages:send") {
            state.send_requests.fetch_add(1, Ordering::SeqCst);
            state
                .send_log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(captured);
            state
                .send_reply
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        } else {
            (404, json!({"error": {"message": "fixture: unknown path"}}))
        };
        let (status, reply_body) = (status, reply_body.to_string());
        let mut response = format!(
            "HTTP/1.1 {} {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
            status,
            reason_phrase(status),
            reply_body.len(),
        );
        if (300..400).contains(&status) {
            // A redirect target that cannot be reached: a client that follows
            // redirects would fail here instead of seeing the 3xx itself.
            response.push_str("location: http://127.0.0.1:1/unreachable\r\n");
        }
        response.push_str("\r\n");
        response.push_str(&reply_body);
        stream.write_all(response.as_bytes())?;
        stream.flush()?;
        let _ = stream.shutdown(Shutdown::Both);
        Ok(())
    }

    fn reason_phrase(status: u16) -> &'static str {
        match status {
            200 => "OK",
            302 => "Found",
            400 => "Bad Request",
            401 => "Unauthorized",
            404 => "Not Found",
            408 => "Request Timeout",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            503 => "Service Unavailable",
            _ => "Fixture",
        }
    }

    fn base64url_segment_valid(segment: &str) -> bool {
        !segment.is_empty()
            && !segment.contains('=')
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }

    fn assert_well_formed_scoped_jwt(
        assertion: &str,
        expected_issuer: &str,
        expected_audience: &str,
    ) {
        let segments: Vec<&str> = assertion.split('.').collect();
        assert_eq!(
            segments.len(),
            3,
            "JWT must have header.payload.signature segments"
        );
        assert!(
            base64url_segment_valid(segments[0]),
            "header segment must be unpadded base64url"
        );
        assert!(
            base64url_segment_valid(segments[1]),
            "claims segment must be unpadded base64url"
        );
        assert!(
            base64url_segment_valid(segments[2]),
            "signature segment must be unpadded base64url"
        );
        use ring::signature::{KeyPair, UnparsedPublicKey, RSA_PKCS1_2048_8192_SHA256};
        let key = super::parse_private_key(test_key_pem()).unwrap();
        UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, key.public_key().as_ref())
            .verify(
                assertion.rsplit_once('.').unwrap().0.as_bytes(),
                &URL_SAFE_NO_PAD.decode(segments[2]).unwrap(),
            )
            .expect("RS256 signature must verify with the fixture public key");

        let header: Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(segments[0])
                .expect("header decodes as base64url"),
        )
        .expect("header is JSON");
        assert_eq!(
            header,
            json!({"alg": "RS256", "typ": "JWT"}),
            "header must be an RS256 JWT"
        );

        let claims: Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(segments[1])
                .expect("claims decode as base64url"),
        )
        .expect("claims are JSON");
        assert_eq!(
            claims["iss"], expected_issuer,
            "issuer must be the service account email"
        );
        assert_eq!(
            claims["scope"], "https://www.googleapis.com/auth/firebase.messaging",
            "scope must be firebase.messaging only"
        );
        assert_eq!(
            claims["aud"], expected_audience,
            "aud must be the token endpoint"
        );
        let iat = claims["iat"].as_u64().expect("iat present");
        let exp = claims["exp"].as_u64().expect("exp present");
        assert!(exp > iat, "exp must be after iat");
        assert!(
            exp - iat <= 3600,
            "assertion lifetime must be at most one hour"
        );
    }

    fn parse_form(body: &str) -> BTreeMap<String, String> {
        body.split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                (percent_decode(name), percent_decode(value))
            })
            .collect()
    }

    fn percent_decode(input: &str) -> String {
        let bytes = input.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).expect("utf8 escape");
                out.push(u8::from_str_radix(hex, 16).expect("valid hex escape"));
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).expect("decoded form is utf8")
    }

    fn unreachable_base_url() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind probe listener");
        let port = listener.local_addr().expect("probe port").port();
        drop(listener);
        format!("http://127.0.0.1:{port}")
    }

    // ------------------------------------------------------------------
    // Contract tests.
    // ------------------------------------------------------------------

    #[test]
    fn adapter_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<super::Fcm>();
    }

    #[test]
    fn endpoints_are_fixed_and_token_uri_is_ignored() {
        for id in ["", "../other", "foo?key=secret", "%2f", r"x\y"] {
            assert!(super::Fcm::from_service_account(service_account_json(id).as_bytes()).is_err());
        }
        let fcm =
            super::Fcm::from_service_account(service_account_json(TEST_PROJECT_ID).as_bytes())
                .expect("service account accepted");
        assert_eq!(fcm.token_url, "https://oauth2.googleapis.com/token");
        assert_eq!(
            fcm.send_url,
            "https://fcm.googleapis.com/v1/projects/fixture-project/messages:send"
        );
    }

    #[test]
    fn sends_data_only_message_over_authenticated_v1_endpoint() {
        let fixture = Fixture::new();
        let fcm = fixture.adapter();
        assert_ok(
            fcm.send("device-token-1", &challenge_data()),
            "send succeeds",
        );

        assert_eq!(fixture.state.token_requests.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.state.send_requests.load(Ordering::SeqCst), 1);

        // The token request is a form POST carrying a well-formed RS256 JWT
        // scoped only to firebase.messaging and addressed to the token endpoint.
        let token_request = fixture
            .state
            .token_request
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .expect("token request captured");
        assert_eq!(token_request.method, "POST");
        assert_eq!(token_request.path, "/token");
        assert_eq!(
            token_request.content_type.as_deref(),
            Some("application/x-www-form-urlencoded")
        );
        let form = parse_form(&token_request.body);
        assert_eq!(
            form.get("grant_type").map(String::as_str),
            Some("urn:ietf:params:oauth:grant-type:jwt-bearer")
        );
        let assertion = form.get("assertion").cloned().expect("assertion present");
        assert_well_formed_scoped_jwt(
            &assertion,
            &test_client_email(),
            "https://oauth2.googleapis.com/token",
        );

        // The send request carries the bearer token, JSON content type, and a
        // data-only message targeted at the given device token.
        let send_log = fixture
            .state
            .send_log
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let send_request = &send_log[0];
        assert_eq!(send_request.method, "POST");
        assert_eq!(
            send_request.path,
            "/v1/projects/fixture-project/messages:send"
        );
        assert_eq!(
            send_request.authorization.as_deref(),
            Some("Bearer fixture-access-token")
        );
        assert_eq!(
            send_request.content_type.as_deref(),
            Some("application/json")
        );
        let body: Value = serde_json::from_str(&send_request.body).expect("send body is JSON");
        assert_eq!(
            body,
            json!({"message": {
                "token": "device-token-1",
                "data": {"kind": "challenge", "nonce": "opaque-wake-signal-7f3a9c", "pending_id":"pending-1", "challenge":"challenge-1"}
            }}),
            "message must be data-only and targeted"
        );
    }

    #[test]
    fn caches_access_token_between_sends() {
        let fixture = Fixture::new();
        let fcm = fixture.adapter();
        assert_ok(fcm.send("device-token-1", &challenge_data()), "first send");
        let wake = BTreeMap::from([
            ("kind".into(), "wake".into()),
            ("binding_id".into(), "opaque-id".into()),
        ]);
        assert_ok(fcm.send("device-token-2", &wake), "second send");
        assert_eq!(
            fixture.state.token_requests.load(Ordering::SeqCst),
            1,
            "token must be fetched once"
        );
        assert_eq!(fixture.state.send_requests.load(Ordering::SeqCst), 2);
        let send_log = fixture
            .state
            .send_log
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            serde_json::from_str::<Value>(&send_log[1].body).unwrap(),
            json!({"message":{"token":"device-token-2","data":{"kind":"wake","binding_id":"opaque-id"}}})
        );
        assert_eq!(
            send_log[1].authorization.as_deref(),
            Some("Bearer fixture-access-token")
        );
    }

    #[test]
    fn send_401_invalidates_cached_token_and_is_retryable() {
        let fixture = Fixture::new();
        let fcm = fixture.adapter();
        assert_ok(fcm.send("device-token-1", &challenge_data()), "first send");
        fixture.program_send(
            401,
            json!({"error": {"code": 401, "message": "unauthenticated", "status": "UNAUTHENTICATED"}}),
        );
        assert_error(
            fcm.send("device-token-1", &challenge_data()),
            crate::DeliveryError::Retryable,
        );
        assert_eq!(
            fixture.state.token_requests.load(Ordering::SeqCst),
            1,
            "the rejected attempt must not refetch the token itself"
        );
        fixture.program_send(200, json!({"name": "projects/fixture-project/messages/2"}));
        assert_ok(
            fcm.send("device-token-1", &challenge_data()),
            "send after invalidation",
        );
        assert_eq!(
            fixture.state.token_requests.load(Ordering::SeqCst),
            2,
            "invalidated cache must be refetched on the next send"
        );
    }

    #[test]
    fn unregistered_error_prunes_token() {
        let fixture = Fixture::new();
        let fcm = fixture.adapter();
        fixture.program_send(
            404,
            json!({
                "error": {
                    "code": 404,
                    "message": "Registration token is not registered",
                    "status": "NOT_FOUND",
                    "details": [
                        {
                            "@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError",
                            "errorCode": "UNREGISTERED"
                        }
                    ]
                }
            }),
        );
        assert_error(
            fcm.send("device-token-1", &challenge_data()),
            crate::DeliveryError::Unregistered,
        );
    }

    #[test]
    fn unregistered_text_or_unrelated_detail_never_prunes() {
        let fixture = Fixture::new();
        let fcm = fixture.adapter();
        fixture.program_send(
            400,
            json!({
                "error": {
                    "code": 400,
                    "message": "UNREGISTERED: token invalid",
                    "status": "INVALID_ARGUMENT",
                    "details": [{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"UNREGISTERED"}]
                }
            }),
        );
        assert_error(
            fcm.send("device-token-1", &challenge_data()),
            crate::DeliveryError::Rejected,
        );
    }

    #[test]
    fn other_client_errors_are_rejected() {
        let fixture = Fixture::new();
        let fcm = fixture.adapter();
        fixture.program_send(
            400,
            json!({
                "error": {
                    "code": 400,
                    "message": "Invalid JSON payload",
                    "status": "INVALID_ARGUMENT",
                    "details": [
                        {
                            "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                            "reason": "SENDER_ID_MISMATCH",
                            "domain": "googleapis.com"
                        }
                    ]
                }
            }),
        );
        assert_error(
            fcm.send("device-token-1", &challenge_data()),
            crate::DeliveryError::Rejected,
        );

        fixture.program_send(
            404,
            json!({"error": {"code": 404, "message": "Project not found", "status": "NOT_FOUND"}}),
        );
        assert_error(
            fcm.send("device-token-1", &challenge_data()),
            crate::DeliveryError::Rejected,
        );
    }

    #[test]
    fn redirect_responses_are_not_followed() {
        let fixture = Fixture::new();
        let fcm = fixture.adapter();
        fixture.program_send(
            302,
            json!({"error": {"code": 400, "message": "moved", "status": "INVALID_ARGUMENT"}}),
        );
        assert_error(
            fcm.send("device-token-1", &challenge_data()),
            crate::DeliveryError::Rejected,
        );
        assert_eq!(
            fixture.state.send_requests.load(Ordering::SeqCst),
            1,
            "redirect must not be followed"
        );
        assert_eq!(
            fixture.state.token_requests.load(Ordering::SeqCst),
            1,
            "no extra hops"
        );
    }

    #[test]
    fn rate_limits_and_server_errors_are_retryable() {
        let fixture = Fixture::new();
        let fcm = fixture.adapter();
        for status in [429u16, 500, 503] {
            fixture.program_send(
                status,
                json!({"error": {"code": status, "message": "try later", "status": "UNAVAILABLE"}}),
            );
            assert_error(
                fcm.send("device-token-1", &challenge_data()),
                crate::DeliveryError::Retryable,
            );
        }
        assert_eq!(
            fixture.state.token_requests.load(Ordering::SeqCst),
            1,
            "send failures must not discard a valid token"
        );
    }

    #[test]
    fn transport_failure_is_retryable() {
        let mut fcm =
            super::Fcm::from_service_account(service_account_json(TEST_PROJECT_ID).as_bytes())
                .expect("service account accepted");
        fcm.token_url = format!("{}/token", unreachable_base_url());
        fcm.send_url = format!(
            "{}/v1/projects/{TEST_PROJECT_ID}/messages:send",
            unreachable_base_url()
        );
        assert_error(
            fcm.send("device-token-1", &challenge_data()),
            crate::DeliveryError::Retryable,
        );
    }

    #[test]
    fn token_endpoint_client_error_is_rejected() {
        let fixture = Fixture::new();
        let fcm = fixture.adapter();
        fixture.program_token(
            400,
            json!({"error": "invalid_grant", "error_description": "Invalid JWT signature"}),
        );
        assert_error(
            fcm.send("device-token-1", &challenge_data()),
            crate::DeliveryError::Rejected,
        );
        assert_eq!(
            fixture.state.send_requests.load(Ordering::SeqCst),
            0,
            "no send without a token"
        );
    }

    #[test]
    fn invalid_service_account_is_rejected_without_leaking_secrets() {
        let marker = "SUPER-SECRET-KEY-MATERIAL-0001";

        let not_json = format!("type=service_account&secret={marker}");
        match super::Fcm::from_service_account(not_json.as_bytes()) {
            Ok(_) => panic!("malformed JSON must be rejected"),
            Err(message) => assert!(
                !message.contains(marker),
                "error must not contain secret material: {message}"
            ),
        }

        let bad_key = json!({
            "type": "service_account",
            "project_id": TEST_PROJECT_ID,
            "private_key": format!(
                "-----BEGIN PRIVATE KEY-----\n{marker}\n-----END PRIVATE KEY-----\n"
            ),
            "client_email": test_client_email(),
        })
        .to_string();
        match super::Fcm::from_service_account(bad_key.as_bytes()) {
            Ok(_) => panic!("invalid private key must be rejected"),
            Err(message) => assert!(
                !message.contains(marker),
                "error must not contain secret material: {message}"
            ),
        }

        let missing =
            json!({"type": "service_account", "client_email": test_client_email()}).to_string();
        assert!(
            super::Fcm::from_service_account(missing.as_bytes()).is_err(),
            "missing fields must be rejected"
        );
    }
}
