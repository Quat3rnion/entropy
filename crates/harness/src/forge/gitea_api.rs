//! Fixed-instance API v1 transport for Forgejo, Gitea and Codeberg.

use super::remote::safe_part;
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, LINK};
use reqwest::{redirect, StatusCode};
use serde_json::Value;
use std::fmt;
use std::io::Read;
use std::time::Duration;
use url::Url;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REPLY_BYTES: u64 = 4 * 1024 * 1024;
const PAGE_SIZE: usize = 50;

/// Controller-configured web base, including any port and path prefix.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Instance(Url);

impl Instance {
    pub(crate) fn parse(input: &str) -> Result<Self, ApiError> {
        Self::parse_base(input, "https")
    }

    #[cfg(test)]
    pub(crate) fn parse_fixture(input: &str) -> Result<Self, ApiError> {
        let instance = Self::parse_base(input, "http")?;
        match instance.0.host() {
            Some(url::Host::Ipv4(ip)) if ip.is_loopback() => Ok(instance),
            Some(url::Host::Ipv6(ip)) if ip.is_loopback() => Ok(instance),
            _ => Err(ApiError::InvalidInstance),
        }
    }

    fn parse_base(input: &str, allowed_scheme: &str) -> Result<Self, ApiError> {
        // Check the original path before Url can remove dot segments or
        // interpret a backslash or encoded component differently.
        let (scheme, after_scheme) = input.split_once("://").ok_or(ApiError::InvalidInstance)?;
        if !scheme.eq_ignore_ascii_case(allowed_scheme)
            || input.contains(['\\', '?', '#', '%'])
            || input
                .bytes()
                .any(|byte| byte.is_ascii_control() || byte == b' ')
        {
            return Err(ApiError::InvalidInstance);
        }
        let (authority, path) = after_scheme.split_once('/').unwrap_or((after_scheme, ""));
        if authority.is_empty() || authority.contains('@') || authority.ends_with(':') {
            return Err(ApiError::InvalidInstance);
        }
        let path = path.strip_suffix('/').unwrap_or(path);
        if (path.is_empty() && after_scheme.ends_with("//"))
            || (!path.is_empty()
                && !path.split('/').all(|segment| {
                    segment != "."
                        && segment != ".."
                        && segment
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
                        && !segment.is_empty()
                }))
        {
            return Err(ApiError::InvalidInstance);
        }
        let mut url = Url::parse(input).map_err(|_| ApiError::InvalidInstance)?;
        if url.host().is_none() || url.port() == Some(0) {
            return Err(ApiError::InvalidInstance);
        }
        url.path_segments_mut()
            .map_err(|_| ApiError::InvalidInstance)?
            .pop_if_empty();
        Ok(Self(url))
    }

    pub(crate) fn as_url(&self) -> &Url {
        &self.0
    }
}

/// Exactly two wire segments. This value cannot carry an authority or prefix.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RepoPath {
    owner: String,
    repo: String,
}

impl RepoPath {
    pub(crate) fn parse(input: &str) -> Result<Self, ApiError> {
        let (owner, repo) = input.split_once('/').ok_or(ApiError::InvalidRepository)?;
        if !safe_part(owner) || !safe_part(repo) {
            return Err(ApiError::InvalidRepository);
        }
        Ok(Self {
            owner: owner.into(),
            repo: repo.into(),
        })
    }

    pub(crate) fn segments(&self) -> [&str; 2] {
        [&self.owner, &self.repo]
    }
}

/// Does not store error causes or copy strings from the request or response.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ApiError {
    InvalidInstance,
    InvalidRepository,
    InvalidToken,
    InvalidParameter,
    Transport,
    UnexpectedStatus(u16),
    ReplyTooLarge,
    InvalidReply,
    IssueIsPullRequest,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidInstance => "Invalid forge instance URL.",
            Self::InvalidRepository => "Invalid forge repository path.",
            Self::InvalidToken => "Invalid forge API token.",
            Self::InvalidParameter => "Invalid forge API parameter.",
            Self::Transport => "The forge API request failed.",
            Self::UnexpectedStatus(code) => {
                return write!(f, "The forge API returned HTTP {code}.");
            }
            Self::ReplyTooLarge => "The forge API reply is too large.",
            Self::InvalidReply => "Invalid forge API reply.",
            Self::IssueIsPullRequest => "The forge item is a pull request, not an issue.",
        })
    }
}

impl std::error::Error for ApiError {}

/// One result page. The only continuation is a checked local page number.
#[derive(Debug)]
pub(crate) struct Page {
    pub(crate) items: Vec<Value>,
    pub(crate) next: Option<u32>,
}

/// The caller must select the trusted instance before supplying its token.
/// Neither a repository nor a reply can select a new request origin.
pub(crate) struct GiteaApi {
    instance: Instance,
    client: Client,
    authorization: Option<HeaderValue>,
}

impl GiteaApi {
    pub(crate) fn new(instance: Instance, token: Option<&str>) -> Result<Self, ApiError> {
        let authorization = token
            .map(|token| {
                if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
                    return Err(ApiError::InvalidToken);
                }
                let mut value = HeaderValue::from_str(&format!("token {token}"))
                    .map_err(|_| ApiError::InvalidToken)?;
                value.set_sensitive(true);
                Ok(value)
            })
            .transpose()?;
        let client = Client::builder()
            .https_only(instance.as_url().scheme() == "https")
            .redirect(redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .build()
            .map_err(|_| ApiError::Transport)?;
        Ok(Self {
            instance,
            client,
            authorization,
        })
    }

    pub(crate) fn version(&self) -> Result<Value, ApiError> {
        string_object(self.object(None, &["version"])?, "version")
    }

    pub(crate) fn current_user(&self) -> Result<Value, ApiError> {
        string_object(self.object(None, &["user"])?, "login")
    }

    pub(crate) fn issues(&self, repo: &RepoPath, page: u32) -> Result<Page, ApiError> {
        let mut result = self.list(
            repo,
            &["issues"],
            page,
            &[("type", "issues"), ("state", "all")],
        )?;
        result.items.retain(|item| !is_pull_request(item));
        Ok(result)
    }

    pub(crate) fn issue(&self, repo: &RepoPath, number: u64) -> Result<Value, ApiError> {
        let id = issue_number(number)?;
        let item = self.object(Some(repo), &["issues", &id])?;
        if is_pull_request(&item) {
            return Err(ApiError::IssueIsPullRequest);
        }
        numbered_object(item, number)
    }

    pub(crate) fn pulls(&self, repo: &RepoPath, page: u32) -> Result<Page, ApiError> {
        self.list(repo, &["pulls"], page, &[("state", "all")])
    }

    pub(crate) fn pull(&self, repo: &RepoPath, number: u64) -> Result<Value, ApiError> {
        let id = issue_number(number)?;
        numbered_object(self.object(Some(repo), &["pulls", &id])?, number)
    }

    pub(crate) fn branches(&self, repo: &RepoPath, page: u32) -> Result<Vec<Value>, ApiError> {
        Ok(self.list(repo, &["branches"], page, &[])?.items)
    }

    pub(crate) fn branch(&self, repo: &RepoPath, name: &str) -> Result<Value, ApiError> {
        if !name.split('/').all(safe_part) {
            return Err(ApiError::InvalidParameter);
        }
        let item = self.object(Some(repo), &["branches", name])?;
        if item["name"].as_str() != Some(name) {
            return Err(ApiError::InvalidReply);
        }
        Ok(item)
    }

    pub(crate) fn reviews(
        &self,
        repo: &RepoPath,
        number: u64,
        page: u32,
    ) -> Result<Vec<Value>, ApiError> {
        let id = issue_number(number)?;
        Ok(self
            .list(repo, &["pulls", &id, "reviews"], page, &[])?
            .items)
    }

    pub(crate) fn commit_statuses(
        &self,
        repo: &RepoPath,
        sha: &str,
        page: u32,
    ) -> Result<Vec<Value>, ApiError> {
        if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(ApiError::InvalidParameter);
        }
        Ok(self
            .list(repo, &["commits", sha, "statuses"], page, &[])?
            .items)
    }

    fn object(&self, repo: Option<&RepoPath>, tail: &[&str]) -> Result<Value, ApiError> {
        let (value, _) = self.get(self.endpoint(repo, tail), None)?;
        if !value.is_object() {
            return Err(ApiError::InvalidReply);
        }
        Ok(value)
    }

    fn list(
        &self,
        repo: &RepoPath,
        tail: &[&str],
        page: u32,
        query: &[(&str, &str)],
    ) -> Result<Page, ApiError> {
        if page == 0 {
            return Err(ApiError::InvalidParameter);
        }
        let mut url = self.endpoint(Some(repo), tail);
        url.query_pairs_mut()
            .extend_pairs(query)
            .append_pair("page", &page.to_string())
            .append_pair("limit", &PAGE_SIZE.to_string());
        let (value, pagination) = self.get(url, Some(page))?;
        match value {
            Value::Array(items) if items.iter().all(Value::is_object) => Ok(Page {
                next: if pagination.unwrap_or(items.len() >= PAGE_SIZE) {
                    page.checked_add(1)
                } else {
                    None
                },
                items,
            }),
            _ => Err(ApiError::InvalidReply),
        }
    }

    fn endpoint(&self, repo: Option<&RepoPath>, tail: &[&str]) -> Url {
        let mut url = self.instance.as_url().clone();
        let mut segments = url
            .path_segments_mut()
            .expect("validated HTTPS or fixture URL");
        segments.pop_if_empty().extend(["api", "v1"]);
        if let Some(repo) = repo {
            segments.push("repos").extend(repo.segments());
        }
        segments.extend(tail.iter().copied());
        drop(segments);
        url
    }

    fn get(&self, url: Url, page: Option<u32>) -> Result<(Value, Option<bool>), ApiError> {
        // RequestBuilder's timeout covers the full response, not each read.
        let mut request = self
            .client
            .get(url)
            .header(ACCEPT, "application/json")
            .timeout(REQUEST_TIMEOUT);
        if let Some(value) = &self.authorization {
            request = request.header(AUTHORIZATION, value.clone());
        }
        let response = request.send().map_err(|_| ApiError::Transport)?;
        if response.status() != StatusCode::OK {
            return Err(ApiError::UnexpectedStatus(response.status().as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_REPLY_BYTES)
        {
            return Err(ApiError::ReplyTooLarge);
        }
        let pagination = page.and_then(|page| has_next_page(response.headers(), page));
        let mut body = Vec::new();
        response
            .take(MAX_REPLY_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(|_| ApiError::Transport)?;
        if body.len() as u64 > MAX_REPLY_BYTES {
            return Err(ApiError::ReplyTooLarge);
        }
        let value = serde_json::from_slice(&body).map_err(|_| ApiError::InvalidReply)?;
        if let Some(token) = self
            .authorization
            .as_ref()
            .and_then(|header| header.to_str().ok())
            .and_then(|header| header.strip_prefix("token "))
        {
            if contains_secret(&value, token) {
                return Err(ApiError::InvalidReply);
            }
        }
        Ok((value, pagination))
    }
}

fn has_next_page(headers: &HeaderMap, page: u32) -> Option<bool> {
    // Forgejo/Gitea report pagination as links. Use the relation only and
    // discard the target; even a cross-origin link cannot choose the next URL.
    let mut recognized = false;
    for header in headers.get_all(LINK) {
        let Ok(text) = header.to_str() else {
            continue;
        };
        for link in text.split(',').map(str::trim) {
            let Some((_, parameters)) = link.strip_prefix('<').and_then(|s| s.split_once('>'))
            else {
                continue;
            };
            for param in parameters.split(';').map(str::trim) {
                match param {
                    "rel=\"next\"" | "rel=next" => return Some(true),
                    "rel=\"first\"" | "rel=first" | "rel=\"prev\"" | "rel=prev"
                    | "rel=\"last\"" | "rel=last" => recognized = true,
                    _ => {}
                }
            }
        }
    }
    if recognized {
        return Some(false);
    }
    let total = headers
        .get("x-total-count")?
        .to_str()
        .ok()?
        .parse::<u64>()
        .ok()?;
    Some(total > u64::from(page) * PAGE_SIZE as u64)
}

fn contains_secret(value: &Value, token: &str) -> bool {
    match value {
        Value::String(text) => text.contains(token),
        Value::Array(values) => values.iter().any(|value| contains_secret(value, token)),
        Value::Object(entries) => entries
            .iter()
            .any(|(key, value)| key.contains(token) || contains_secret(value, token)),
        _ => false,
    }
}

fn issue_number(number: u64) -> Result<String, ApiError> {
    if number == 0 {
        return Err(ApiError::InvalidParameter);
    }
    Ok(number.to_string())
}

fn string_object(value: Value, key: &str) -> Result<Value, ApiError> {
    if !value[key]
        .as_str()
        .is_some_and(|text| !text.trim().is_empty())
    {
        return Err(ApiError::InvalidReply);
    }
    Ok(value)
}

fn numbered_object(value: Value, number: u64) -> Result<Value, ApiError> {
    if value["number"].as_u64() != Some(number) {
        return Err(ApiError::InvalidReply);
    }
    Ok(value)
}

fn is_pull_request(value: &Value) -> bool {
    !value["pull_request"].is_null()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{SocketAddr, TcpListener};
    use std::thread::{self, JoinHandle};

    /// The limit of a wait for something that must come.
    const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

    #[test]
    fn instance_and_repo_reject_ambiguous_or_untrusted_url_parts() {
        let instance = Instance::parse("https://Forge.Example:8443/team/forge/").unwrap();
        assert_eq!(
            instance.as_url().as_str(),
            "https://forge.example:8443/team/forge"
        );
        assert_eq!(
            Instance::parse("https://codeberg.org")
                .unwrap()
                .as_url()
                .as_str(),
            "https://codeberg.org/"
        );
        for input in [
            "http://forge.example",
            "http://127.0.0.1:8443",
            "https:/forge.example",
            "https:///forge.example",
            "https://@forge.example",
            "https://user:secret@forge.example",
            "https://forge.example?",
            "https://forge.example/#fragment",
            "https://forge.example/a/../b",
            "https://forge.example/a/%2e%2E",
            "https://forge.example/a%2fb",
            "https://forge.example/a%252fb",
            "https://forge.example/a//b",
            "https://forge.example//",
            "https://forge.example\\a",
            "https://forge.example/a\tb",
        ] {
            assert_eq!(
                Instance::parse(input).unwrap_err(),
                ApiError::InvalidInstance
            );
        }
        assert!(Instance::parse_fixture("http://192.0.2.1:8000").is_err());
        for input in [
            "https://other.example/org/repo",
            "//other.example",
            "org/..",
            "./repo",
            "org/%2e%2e",
            "org/repo?arg",
            "org/repo#arg",
            "org/repo\\name",
            "org/nested/repo",
            "org/repo/",
        ] {
            assert_eq!(
                RepoPath::parse(input).unwrap_err(),
                ApiError::InvalidRepository
            );
        }
        assert!(RepoPath::parse("some-org/Repo_1.2").is_ok());
    }

    /// One fixture response on an ephemeral loopback port. Return the request
    /// target and headers observed by the server, without making live calls.
    fn serve(response: Vec<u8>) -> (SocketAddr, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TEST_WAIT)).unwrap();
            stream.set_write_timeout(Some(TEST_WAIT)).unwrap();
            let request = BufReader::new(&stream)
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect();
            // An oversized reply can be rejected while the server is writing.
            let _ = stream.write_all(&response);
            request
        });
        (addr, handle)
    }

    fn wire_reply(status: u16, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status} fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    fn fixture_client(addr: SocketAddr) -> GiteaApi {
        GiteaApi::new(
            Instance::parse_fixture(&format!("http://{addr}/private/forge/")).unwrap(),
            Some("fixture-token"),
        )
        .unwrap()
    }

    #[test]
    fn get_endpoints_stay_under_the_instance_path_and_send_the_token_there() {
        let repo = RepoPath::parse("some-org/Repo_1.2").unwrap();
        let sha = "3ac10a8de4b48007d2d8f5019961aefdbed4e39a";
        let path_prefix = "/private/forge/api/v1";
        let (addr, read) = serve(wire_reply(200, r#"{"version":"10.0.0"}"#));
        assert_eq!(fixture_client(addr).version().unwrap()["version"], "10.0.0");
        let request = read.join().unwrap();
        assert_eq!(request[0], format!("GET {path_prefix}/version HTTP/1.1"));
        assert!(request
            .iter()
            .any(|line| line == "authorization: token fixture-token"));
        assert!(request.iter().any(|line| line == &format!("host: {addr}")));

        let (addr, read) = serve(wire_reply(200, r#"{"login":"reader"}"#));
        assert_eq!(
            fixture_client(addr).current_user().unwrap()["login"],
            "reader"
        );
        assert_eq!(
            read.join().unwrap()[0],
            format!("GET {path_prefix}/user HTTP/1.1")
        );

        let repo_prefix = format!("{path_prefix}/repos/some-org/Repo_1.2");
        let (addr, read) = serve(wire_reply(
            200,
            r#"[{"number":7,"pull_request":{}},{"number":8,"pull_request":null},{"number":9}]"#,
        ));
        let issues = fixture_client(addr).issues(&repo, 2).unwrap();
        assert_eq!(issues.items.len(), 2);
        assert_eq!(issues.items[0]["number"], 8);
        assert_eq!(issues.items[1]["number"], 9);
        assert_eq!(issues.next, None);
        assert_eq!(
            read.join().unwrap()[0],
            format!("GET {repo_prefix}/issues?type=issues&state=all&page=2&limit=50 HTTP/1.1")
        );

        let (addr, read) = serve(wire_reply(200, r#"{"number":7,"pull_request":{}}"#));
        let error = fixture_client(addr).issue(&repo, 7).unwrap_err();
        assert_eq!(error, ApiError::IssueIsPullRequest);
        assert_eq!(
            read.join().unwrap()[0],
            format!("GET {repo_prefix}/issues/7 HTTP/1.1")
        );

        let (addr, read) = serve(wire_reply(200, r#"{"number":8}"#));
        assert_eq!(fixture_client(addr).issue(&repo, 8).unwrap()["number"], 8);
        assert_eq!(
            read.join().unwrap()[0],
            format!("GET {repo_prefix}/issues/8 HTTP/1.1")
        );

        let (addr, read) = serve(wire_reply(200, "[]"));
        assert!(fixture_client(addr)
            .pulls(&repo, 1)
            .unwrap()
            .items
            .is_empty());
        assert_eq!(
            read.join().unwrap()[0],
            format!("GET {repo_prefix}/pulls?state=all&page=1&limit=50 HTTP/1.1")
        );

        let (addr, read) = serve(wire_reply(200, r#"{"number":7}"#));
        assert_eq!(fixture_client(addr).pull(&repo, 7).unwrap()["number"], 7);
        assert_eq!(
            read.join().unwrap()[0],
            format!("GET {repo_prefix}/pulls/7 HTTP/1.1")
        );

        let (addr, read) = serve(wire_reply(200, r#"[{"name":"main"}]"#));
        assert_eq!(
            fixture_client(addr).branches(&repo, 1).unwrap()[0]["name"],
            "main"
        );
        assert_eq!(
            read.join().unwrap()[0],
            format!("GET {repo_prefix}/branches?page=1&limit=50 HTTP/1.1")
        );

        let (addr, read) = serve(wire_reply(200, r#"{"name":"feature/nested"}"#));
        assert_eq!(
            fixture_client(addr)
                .branch(&repo, "feature/nested")
                .unwrap()["name"],
            "feature/nested"
        );
        assert_eq!(
            read.join().unwrap()[0],
            format!("GET {repo_prefix}/branches/feature%2Fnested HTTP/1.1")
        );

        let (addr, read) = serve(wire_reply(200, r#"[{"state":"APPROVED"}]"#));
        assert_eq!(
            fixture_client(addr).reviews(&repo, 7, 3).unwrap()[0]["state"],
            "APPROVED"
        );
        assert_eq!(
            read.join().unwrap()[0],
            format!("GET {repo_prefix}/pulls/7/reviews?page=3&limit=50 HTTP/1.1")
        );

        let (addr, read) = serve(wire_reply(200, r#"[{"status":"success"}]"#));
        assert_eq!(
            fixture_client(addr).commit_statuses(&repo, sha, 1).unwrap()[0]["status"],
            "success"
        );
        assert_eq!(
            read.join().unwrap()[0],
            format!("GET {repo_prefix}/commits/{sha}/statuses?page=1&limit=50 HTTP/1.1")
        );
    }

    #[test]
    fn list_paging_returns_local_page_numbers_even_if_issues_are_filtered() {
        let repo = RepoPath::parse("org/repo").unwrap();
        let body = format!("[{}]", vec![r#"{"pull_request":{}}"#; 50].join(","));
        let (addr, read) = serve(wire_reply(200, &body));
        let page = fixture_client(addr).issues(&repo, 2).unwrap();
        assert!(page.items.is_empty());
        assert_eq!(page.next, Some(3));
        read.join().unwrap();

        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        other.set_nonblocking(true).unwrap();
        let port = other.local_addr().unwrap().port();
        let (addr, read) = serve(
            format!(
                "HTTP/1.1 200 OK\r\nLink: <http://localhost:{port}/take-token?page=999>; rel=\"next\"\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]"
            )
            .into_bytes()
        );
        assert_eq!(fixture_client(addr).pulls(&repo, 1).unwrap().next, Some(2));
        read.join().unwrap();
        assert_eq!(
            other.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );

        for (count, next) in [(50, None), (51, Some(2))] {
            let (addr, read) = serve(
                format!(
                    "HTTP/1.1 200 OK\r\nX-Total-Count: {count}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .into_bytes()
            );
            assert_eq!(fixture_client(addr).issues(&repo, 1).unwrap().next, next);
            read.join().unwrap();
        }
        let (addr, read) = serve(wire_reply(200, &body));
        assert_eq!(
            fixture_client(addr).issues(&repo, u32::MAX).unwrap().next,
            None
        );
        read.join().unwrap();
    }

    #[test]
    fn redirect_cannot_forward_the_token_to_a_different_host_or_port() {
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        other.set_nonblocking(true).unwrap();
        let port = other.local_addr().unwrap().port();
        let response = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://localhost:{port}/take-token\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let (addr, read) = serve(response.into_bytes());
        let error = fixture_client(addr).current_user().unwrap_err();
        assert_eq!(error, ApiError::UnexpectedStatus(302));
        assert!(!error.to_string().contains("localhost"));
        assert_eq!(
            read.join().unwrap()[0],
            "GET /private/forge/api/v1/user HTTP/1.1"
        );
        assert_eq!(
            other.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn invalid_endpoint_parameters_fail_before_requesting() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = fixture_client(listener.local_addr().unwrap());
        let repo = RepoPath::parse("org/repo").unwrap();
        assert_eq!(
            client.pull(&repo, 0).unwrap_err(),
            ApiError::InvalidParameter
        );
        assert_eq!(
            client.issues(&repo, 0).unwrap_err(),
            ApiError::InvalidParameter
        );
        for name in [
            "../main",
            "main/..",
            "https://another.example",
            "main%2Ffeature",
        ] {
            assert_eq!(
                client.branch(&repo, name).unwrap_err(),
                ApiError::InvalidParameter
            );
        }
        assert_eq!(
            client
                .commit_statuses(&repo, "https://another.example", 1)
                .unwrap_err(),
            ApiError::InvalidParameter
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn unexpected_statuses_are_not_successes_and_hide_remote_error_details() {
        for status in [201, 204, 401, 403, 404, 429, 500] {
            let (addr, read) = serve(wire_reply(status, r#"{"message":"remote-secret"}"#));
            let error = fixture_client(addr).version().unwrap_err();
            assert_eq!(error, ApiError::UnexpectedStatus(status));
            assert!(!error.to_string().contains("remote-secret"));
            assert!(!error.to_string().contains("fixture-token"));
            read.join().unwrap();
        }
    }

    #[test]
    fn malformed_and_oversized_replies_fail_closed() {
        for body in ["", "<html>not JSON</html>", "[]", "{", "{}"] {
            let (addr, read) = serve(wire_reply(200, body));
            let error = fixture_client(addr).version().unwrap_err();
            assert_eq!(error, ApiError::InvalidReply);
            read.join().unwrap();
        }
        // No Content-Length: the cap also applies while reading the body.
        let body = "x".repeat(MAX_REPLY_BYTES as usize + 1);
        let response = format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{body}");
        let (addr, read) = serve(response.into_bytes());
        assert_eq!(
            fixture_client(addr).version().unwrap_err(),
            ApiError::ReplyTooLarge
        );
        read.join().unwrap();
    }

    #[test]
    fn success_replies_cannot_echo_the_token_in_json_strings_or_keys() {
        for body in [
            r#"{"login":"echoed fixture\u002dtoken"}"#,
            r#"{"login":"reader","nested":[{"fixture-token":"value"}]}"#,
        ] {
            let (addr, read) = serve(wire_reply(200, body));
            let error = fixture_client(addr).current_user().unwrap_err();
            assert_eq!(error, ApiError::InvalidReply);
            assert!(!error.to_string().contains("fixture-token"));
            read.join().unwrap();
        }
    }
}
