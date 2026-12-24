//! Read-only transports for GitHub.com.

use super::{safe_part, ForgeError};
use crate::forge_cli::{retry_delay, GhCli};
use percent_encoding::percent_decode_str;
use reqwest::blocking::{Client, Response};
use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, LINK, RETRY_AFTER, USER_AGENT,
};
use reqwest::StatusCode;
use serde_json::Value;
use std::io::Read;
use std::time::Duration;
use url::Url;

const API_BASE: &str = "https://api.github.com/";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REPLY_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 8 * 1024;
const MAX_TOKEN_BYTES: usize = 4 * 1024;
const DEFAULT_RETRY: Duration = Duration::from_secs(60);
const MAX_RETRY: Duration = Duration::from_secs(86_400);

pub(crate) struct GitHub(Transport);

enum Transport {
    Host(GhCli),
    Pat(Pat),
}

impl GitHub {
    pub(crate) fn host_cli() -> Self {
        Self(Transport::Host(GhCli {
            host: Some("github.com".into()),
        }))
    }

    pub(crate) fn stored_pat(token: &str) -> Result<Self, ForgeError> {
        Pat::new(Url::parse(API_BASE).expect("fixed GitHub API URL"), token)
            .map(Transport::Pat)
            .map(Self)
    }

    pub(crate) fn secondary_pat(host: &str, token: &str) -> Result<Self, ForgeError> {
        if host == "github.com" {
            return Self::stored_pat(token);
        }
        let base = Url::parse(&format!("https://{host}/api/v3/")).map_err(|_| invalid_path())?;
        if base.origin().ascii_serialization() != format!("https://{host}") {
            return Err(invalid_path());
        }
        #[cfg(test)]
        let base = if host
            .parse::<std::net::SocketAddr>()
            .is_ok_and(|addr| addr.ip().is_loopback())
        {
            Url::parse(&format!("http://{host}/api/v3/")).unwrap()
        } else {
            base
        };
        Pat::new(base, token).map(Transport::Pat).map(Self)
    }

    pub(crate) fn as_host_cli(&self) -> Option<&GhCli> {
        match &self.0 {
            Transport::Host(cli) => Some(cli),
            Transport::Pat(_) => None,
        }
    }

    pub(crate) fn open_secondary_draft(
        &self,
        repo: &str,
        body: &Value,
    ) -> Result<Value, ForgeError> {
        let Transport::Pat(pat) = &self.0 else {
            return Err(ForgeError::Denied);
        };
        let url = pat
            .base
            .join(&format!("repos/{repo}/pulls"))
            .map_err(|_| invalid_path())?;
        let response = pat
            .client
            .post(url)
            .timeout(REQUEST_TIMEOUT)
            .header(USER_AGENT, "Entropy")
            .header(AUTHORIZATION, pat.authorization.clone())
            .json(body)
            .send()
            .map_err(|_| request_failed())?;
        if !response.status().is_success() {
            return Err(request_failed());
        }
        response_json(response)
    }

    pub(crate) fn feed_page(&self, path: &str) -> Result<(Value, Option<String>), ForgeError> {
        match &self.0 {
            Transport::Host(cli) => {
                relative_path(path)?;
                cli.feed_page(path)
            }
            Transport::Pat(pat) => pat.feed_page(path).map_err(|error| match error {
                ForgeError::Read(message) => read_error(redact(&message, pat.token())),
                other => other,
            }),
        }
    }

    pub(crate) fn feed_api(&self, path: &str) -> Result<Value, ForgeError> {
        if let Some(cli) = self.as_host_cli() {
            relative_path(path)?;
            cli.feed_api(path)
        } else {
            self.feed_page(path).map(|(value, _)| value)
        }
    }

    #[cfg(test)]
    fn loopback(addr: std::net::SocketAddr, token: &str) -> Result<Self, ForgeError> {
        assert!(addr.ip().is_loopback());
        Pat::new(
            Url::parse(&format!("http://{addr}/")).expect("loopback socket URL"),
            token,
        )
        .map(Transport::Pat)
        .map(Self)
    }
}

struct Pat {
    base: Url,
    client: Client,
    authorization: HeaderValue,
}

impl Pat {
    fn new(base: Url, token: &str) -> Result<Self, ForgeError> {
        if token.is_empty()
            || token.len() > MAX_TOKEN_BYTES
            || !token.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(read_error("Invalid GitHub API token."));
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| read_error("Invalid GitHub API token."))?;
        authorization.set_sensitive(true);
        let client = Client::builder()
            .https_only(base.scheme() == "https")
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .build()
            .map_err(|_| request_failed())?;
        Ok(Self {
            base,
            client,
            authorization,
        })
    }

    fn token(&self) -> &str {
        &self.authorization.to_str().expect("visible ASCII header")["Bearer ".len()..]
    }

    fn feed_page(&self, path: &str) -> Result<(Value, Option<String>), ForgeError> {
        let (endpoint, query) = relative_path(path)?;
        let token = self.token();
        if endpoint.contains(token) || query.is_some_and(|query| contains_secret(query, token)) {
            return Err(invalid_path());
        }
        let mut url = self.base.clone();
        url.set_path(&format!("{}{endpoint}", self.base.path()));
        url.set_query(query);
        let response = self
            .client
            .get(url)
            .timeout(REQUEST_TIMEOUT)
            .header(ACCEPT, "application/vnd.github+json")
            .header(USER_AGENT, "Entropy")
            .header(AUTHORIZATION, self.authorization.clone())
            .send()
            .map_err(|_| request_failed())?;
        let status = response.status();
        if !status.is_success() {
            return Err(response_error(response));
        }
        let next = response
            .headers()
            .get_all(LINK)
            .iter()
            .filter_map(|link| link.to_str().ok())
            .find_map(next_query)
            .filter(|query| safe_query(query) && !contains_secret(query, token));
        let mut value = response_json(response)?;
        redact_json(&mut value, token);
        Ok((value, next))
    }
}

fn read_error(message: impl Into<String>) -> ForgeError {
    ForgeError::Read(message.into())
}

fn request_failed() -> ForgeError {
    read_error("The GitHub API request failed.")
}

fn invalid_path() -> ForgeError {
    read_error("Invalid GitHub API path.")
}

fn relative_path(path: &str) -> Result<(&str, Option<&str>), ForgeError> {
    let (endpoint, query) = match path.split_once('?') {
        Some((endpoint, query)) => (endpoint, Some(query)),
        None => (path, None),
    };
    if path.len() > MAX_PATH_BYTES
        || endpoint.starts_with('-')
        || !endpoint.split('/').all(safe_part)
        || query.is_some_and(|query| !safe_query(query))
    {
        return Err(invalid_path());
    }
    Ok((endpoint, query))
}

fn safe_query(query: &str) -> bool {
    if query.len() > MAX_PATH_BYTES {
        return false;
    }
    let mut bytes = query.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'%' => {
                let Some(high) = bytes.next().and_then(|byte| (byte as char).to_digit(16)) else {
                    return false;
                };
                let Some(low) = bytes.next().and_then(|byte| (byte as char).to_digit(16)) else {
                    return false;
                };
                if ((high * 16 + low) as u8).is_ascii_control() {
                    return false;
                }
            }
            b if b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?".contains(&b) => {}
            _ => return false,
        }
    }
    true
}

fn contains_secret(query: &str, token: &str) -> bool {
    query.contains(token)
        || percent_decode_str(query)
            .decode_utf8_lossy()
            .contains(token)
}

fn next_query(header: &str) -> Option<String> {
    header.split('<').skip(1).find_map(|link| {
        let (target, params) = link.split_once('>')?;
        if !params
            .split(',')
            .next()?
            .split(';')
            .skip(1)
            .any(|param| matches!(param.trim(), "rel=\"next\"" | "rel=next"))
        {
            return None;
        }
        // Keep only the cursor. The caller reuses its locally chosen endpoint.
        Url::parse(target).ok()?.query().map(str::to_owned)
    })
}

fn response_error(response: Response) -> ForgeError {
    let status = response.status();
    let headers = response.headers();
    let retry = header_text(headers, RETRY_AFTER.as_str());
    let exhausted = header_text(headers, "x-ratelimit-remaining") == Some("0");
    if status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN && (retry.is_some() || exhausted))
    {
        let delay = retry
            .and_then(retry_delay)
            .or_else(|| {
                let reset = header_text(headers, "x-ratelimit-reset")?
                    .parse::<i64>()
                    .ok()?;
                let seconds = reset.saturating_sub(chrono::Utc::now().timestamp()).max(0);
                Some(Duration::from_secs(seconds as u64))
            })
            .unwrap_or(DEFAULT_RETRY)
            .min(MAX_RETRY);
        return ForgeError::RateLimited(delay);
    }
    // Secondary limits can arrive as HTTP 403 without a retry header.
    if status == StatusCode::FORBIDDEN
        && response_json(response)
            .ok()
            .and_then(|value| Some(value["message"].as_str()?.to_ascii_lowercase()))
            .is_some_and(|message| message.contains("rate limit"))
    {
        return ForgeError::RateLimited(DEFAULT_RETRY);
    }
    read_error(format!("The GitHub API returned HTTP {}.", status.as_u16()))
}

fn header_text<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    headers.get(key)?.to_str().ok().map(str::trim)
}

fn response_json(response: Response) -> Result<Value, ForgeError> {
    let mut body = Vec::new();
    response
        .take(MAX_REPLY_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(|_| request_failed())?;
    if body.len() as u64 > MAX_REPLY_BYTES {
        return Err(read_error("The GitHub API reply is too large."));
    }
    serde_json::from_slice(&body).map_err(|_| read_error("Invalid GitHub API reply."))
}

fn redact(value: &str, token: &str) -> String {
    let redacted = value.replace(token, "[REDACTED]");
    if redacted.contains(token) {
        // A token could overlap the marker. No ASCII token overlaps this one.
        value.replace(token, "�")
    } else {
        redacted
    }
}

fn redact_json(value: &mut Value, token: &str) {
    match value {
        Value::String(text) if text.contains(token) => *text = redact(text, token),
        Value::Array(rows) => rows.iter_mut().for_each(|row| redact_json(row, token)),
        Value::Object(fields) => {
            for (key, mut field) in std::mem::take(fields) {
                redact_json(&mut field, token);
                let key = if key.contains(token) {
                    redact(&key, token)
                } else {
                    key
                };
                fields.insert(key, field);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Ipv4Addr, TcpListener};
    use std::thread;
    use std::time::Duration;

    /// The limit of a wait for something that must come.
    const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

    const TOKEN: &str = "fixture-only-secret";

    fn fixture(response: String) -> (GitHub, thread::JoinHandle<String>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let request = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(TEST_WAIT)).unwrap();
            socket.set_write_timeout(Some(TEST_WAIT)).unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            let _ = socket.write_all(response.as_bytes());
            request
        });
        (GitHub::loopback(addr, TOKEN).unwrap(), request)
    }

    fn reply(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn stored_pat_reads_with_a_bearer_header_and_returns_only_the_next_query() {
        let (client, request) = fixture(reply(
            "200 OK",
            "Link: <https://example.invalid/different/path?page=2&per_page=50>; rel=\"next\"\r\n",
            r#"{"login":"octocat"}"#,
        ));
        let (body, next) = client
            .feed_page("repos/octo/widget/issues?per_page=50")
            .unwrap();
        assert_eq!(body, json!({"login": "octocat"}));
        assert_eq!(next.as_deref(), Some("page=2&per_page=50"));
        let request = request.join().unwrap();
        assert!(request.starts_with("GET /repos/octo/widget/issues?per_page=50 HTTP/1.1\r\n"));
        assert!(request
            .lines()
            .any(|line| line == format!("authorization: Bearer {TOKEN}")));
    }

    #[test]
    fn stored_pat_removes_echoes_from_nested_values_keys_and_cursors() {
        let body = json!({"body": [{"echo": TOKEN, TOKEN: format!("prefix-{TOKEN}-suffix")}]});
        let (client, request) = fixture(reply(
            "200 OK",
            &format!(
                "Link: <https://api.github.com/user?next=%66ixture-only-secret>; rel=\"next\"\r\n"
            ),
            &body.to_string(),
        ));
        let (body, next) = client.feed_page("user").unwrap();
        request.join().unwrap();
        assert_eq!(
            body,
            json!({"body": [{"echo": "[REDACTED]", "[REDACTED]": "prefix-[REDACTED]-suffix"}]})
        );
        assert!(next.is_none());
    }

    #[test]
    fn stored_pat_rejects_unsafe_request_paths_without_sending_a_request() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = GitHub::loopback(listener.local_addr().unwrap(), TOKEN).unwrap();
        for path in [
            "https://example.invalid/user",
            "//example.invalid/user",
            "/user",
            "repos/../user",
            "repos/%2e%2e/user",
            "repos\\user",
            "user#fragment",
            "user?unsafe=\r\n",
            "user?unsafe=%",
            "user?value=fixture-only-secret",
            "user?value=%66ixture-only-secret",
        ] {
            assert_eq!(
                client.feed_api(path),
                Err(ForgeError::Read("Invalid GitHub API path.".into()))
            );
        }
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn stored_pat_does_not_follow_redirects_or_return_error_bodies() {
        let destination = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        destination.set_nonblocking(true).unwrap();
        let (client, request) = fixture(reply(
            "302 Found",
            &format!(
                "Location: http://{}/user\r\n",
                destination.local_addr().unwrap()
            ),
            TOKEN,
        ));
        assert_eq!(
            client.feed_api("user"),
            Err(ForgeError::Read("The GitHub API returned HTTP 302.".into()))
        );
        request.join().unwrap();
        assert_eq!(
            destination.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        let (client, request) = fixture(reply("401 Unauthorized", "", TOKEN));
        assert_eq!(
            client.feed_api("user"),
            Err(ForgeError::Read("The GitHub API returned HTTP 401.".into()))
        );
        request.join().unwrap();
    }

    #[test]
    fn stored_pat_distinguishes_rate_limits_from_other_forbidden_responses() {
        for (status, headers, body, expected) in [
            (
                "429 Too Many Requests",
                "Retry-After: 27\r\n",
                TOKEN,
                ForgeError::RateLimited(Duration::from_secs(27)),
            ),
            (
                "403 Forbidden",
                "",
                r#"{"message":"You have exceeded a secondary rate limit."}"#,
                ForgeError::RateLimited(Duration::from_secs(60)),
            ),
            (
                "403 Forbidden",
                "",
                TOKEN,
                ForgeError::Read("The GitHub API returned HTTP 403.".into()),
            ),
        ] {
            let (client, request) = fixture(reply(status, headers, body));
            assert_eq!(client.feed_api("user"), Err(expected));
            request.join().unwrap();
        }
    }

    #[test]
    fn stored_pat_rejects_an_oversized_streamed_reply() {
        let length = MAX_REPLY_BYTES + 1;
        let (client, request) = fixture(format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n{length:x}\r\n{}\r\n0\r\n\r\n",
            " ".repeat(length as usize)
        ));
        assert_eq!(
            client.feed_api("user"),
            Err(ForgeError::Read(
                "The GitHub API reply is too large.".into()
            ))
        );
        request.join().unwrap();
    }
}
