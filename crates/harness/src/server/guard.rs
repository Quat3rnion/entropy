//! Which HTTP requests reach the API. A web page can send requests to the
//! controller, and can point its own host name at the controller address.

use super::Api;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use tiny_http::Request;

const FOREIGN_HOST: &str =
    "Sign-in is off. Use a loopback address of this controller, or turn sign-in on.";
const FOREIGN_PEER: &str = "Sign-in is off. Connect from the controller host, or turn sign-in on.";
const PROXIED: &str = "Sign-in is off. Turn sign-in on before you use a reverse proxy.";
const CROSS_SITE: &str = "The controller refused a request from another site.";
const NOT_JSON: &str = "Send the request body as application/json.";

fn header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|header| header.field.equiv(name))
        .map(|header| header.value.as_str())
}

/// The session token of an `Authorization: Bearer` header. It wins over the
/// session cookie.
pub(super) fn bearer(request: &Request) -> Option<&str> {
    request
        .headers()
        .iter()
        .filter(|header| header.field.equiv("Authorization"))
        .filter_map(|header| header.value.as_str().strip_prefix("Bearer "))
        .map(str::trim)
        .find(|token| !token.is_empty())
}

/// A proxy states that the client reached it by HTTPS. A web page cannot add
/// this header to a request of another user.
pub(super) fn forwarded_https(request: &Request) -> bool {
    header(request, "X-Forwarded-Proto")
        .and_then(|value| value.split(',').next())
        .is_some_and(|scheme| scheme.trim().eq_ignore_ascii_case("https"))
}

/// Whether a password that the browser sends on this request stayed private:
/// a direct request of this computer, or HTTPS at a proxy that the controller
/// trusts (one on this computer, or one that the operator named).
pub(super) fn private_transport(request: &Request, proxies: &[std::net::IpAddr]) -> bool {
    let Some(peer) = request.remote_addr().map(|peer| peer.ip().to_canonical()) else {
        return false;
    };
    if !forwarded(request) {
        // The name too: a proxy that adds no header passes on the name.
        return peer.is_loopback()
            && header(request, "Host")
                .and_then(host_name)
                .is_some_and(|name| matches!(name.as_str(), "127.0.0.1" | "localhost" | "::1"));
    }
    let schemes: Vec<_> = request
        .headers()
        .iter()
        .filter(|header| header.field.equiv("X-Forwarded-Proto"))
        .flat_map(|header| header.value.as_str().split(','))
        .collect();
    (peer.is_loopback() || proxies.contains(&peer))
        && !schemes.is_empty()
        && schemes
            .iter()
            .all(|scheme| scheme.trim().eq_ignore_ascii_case("https"))
}

/// A request that a proxy passed on. Its peer is the proxy, not the client. A
/// proxy that adds no header cannot be found this way.
pub(super) fn forwarded(request: &Request) -> bool {
    const HEADERS: [&str; 7] = [
        "Forwarded",
        "X-Forwarded-For",
        "X-Forwarded-Host",
        "X-Forwarded-Proto",
        "X-Forwarded-Server",
        "X-Real-IP",
        "Via",
    ];
    HEADERS
        .into_iter()
        .any(|name| header(request, name).is_some())
}

/// The name part of a `Host` value, without the port.
fn host_name(value: &str) -> Option<String> {
    let digits = |port: &str| port.bytes().all(|byte| byte.is_ascii_digit());
    if let Some(rest) = value.strip_prefix('[') {
        let (name, port) = rest.split_once(']')?;
        let port_ok = port.is_empty() || port.strip_prefix(':').is_some_and(digits);
        return (port_ok && name.parse::<std::net::Ipv6Addr>().is_ok()).then(|| name.to_string());
    }
    let name = match value.split_once(':') {
        Some((name, port)) if digits(port) => name,
        Some(_) => return None,
        None => value,
    };
    (!name.is_empty()).then(|| name.to_ascii_lowercase())
}

/// The browser states where a request comes from. `Sec-Fetch-Site` stays
/// correct behind a proxy that rewrites `Host`; without it `Origin` must name
/// the host of the request. Clients that are not browsers send neither.
fn same_origin(request: &Request, forwarded_host: bool) -> bool {
    match header(request, "Sec-Fetch-Site") {
        Some("same-origin") => return true,
        Some("none") | None => {}
        Some(_) => return false,
    }
    let Some(origin) = header(request, "Origin") else {
        return true;
    };
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    let default_port = match scheme {
        // The plain page of a host is not the origin of its HTTPS controller.
        "http" if forwarded_https(request) => return false,
        "http" => ":80",
        "https" => ":443",
        _ => return false,
    };
    let normal = |value: &str| {
        let value = value.to_ascii_lowercase();
        value
            .strip_suffix(default_port)
            .map(str::to_string)
            .unwrap_or(value)
    };
    let authority = normal(authority);
    let names = |name| header(request, name).is_some_and(|host| normal(host) == authority);
    names("Host") || (forwarded_host && names("X-Forwarded-Host"))
}

impl Api {
    /// Accept a network listener while sign-in is off.
    pub(super) fn allow_open_listen() -> bool {
        std::env::var("ENTROPY_ALLOW_OPEN_LISTEN")
            .is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
    }

    /// The configured listen address, so that its host name is accepted when
    /// the operator allows an open network listener.
    pub fn with_listen_name(self, listen: &str) -> Self {
        if let Some(name) = host_name(listen) {
            let _ = self.listen_name.set(name);
        }
        self
    }

    /// Refuse an open network listener before the controller opens its state
    /// and recovers work. State that cannot be read here passes, and
    /// `check_listen` decides after the open.
    pub fn check_listen_before_open(state: &Path, address: SocketAddr) -> Result<(), String> {
        let Some(refusal) = Self::refusal_for(Self::allow_open_listen(), address) else {
            return Ok(());
        };
        let holds = |file: &str, query: &str| {
            let path = state.join(file);
            if matches!(path.try_exists(), Ok(false)) {
                return false;
            }
            rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .and_then(|db| {
                    db.busy_timeout(std::time::Duration::from_secs(5))?;
                    db.query_row(query, [], |row| row.get::<_, bool>(0))
                })
                .unwrap_or(true)
        };
        let signed_in = Self::require_auth_setting()
            || holds(
                "auth.db",
                "SELECT EXISTS(SELECT 1 FROM auth_settings WHERE key = 'required' AND value = '1')",
            )
            || holds("hosts.db", "SELECT EXISTS(SELECT 1 FROM hosts)");
        if signed_in {
            Ok(())
        } else {
            Err(refusal)
        }
    }

    /// Why this listener cannot serve with sign-in off, if it cannot.
    pub(super) fn open_listen_refusal(&self, address: SocketAddr) -> Option<String> {
        Self::refusal_for(self.open_listen, address)
    }

    fn refusal_for(open_listen: bool, address: SocketAddr) -> Option<String> {
        (!open_listen && !address.ip().to_canonical().is_loopback()).then(|| {
            format!(
                "Sign-in is off and {address} is not a loopback address. Set \
                 ENTROPY_REQUIRE_AUTH=1 to turn sign-in on, or set \
                 ENTROPY_ALLOW_OPEN_LISTEN=1 to let every client that reaches this address \
                 control the controller."
            )
        })
    }

    /// Refuse to listen on a network address while sign-in is off.
    pub fn check_listen(&self, address: SocketAddr) -> Result<(), String> {
        match self.open_listen_refusal(address) {
            Some(refusal) if !self.auth_required() => Err(refusal),
            _ => Ok(()),
        }
    }

    fn open_host(&self, value: &str) -> bool {
        let Some(name) = host_name(value) else {
            return false;
        };
        let address = name.parse::<IpAddr>().ok();
        name == "localhost"
            || address.is_some_and(|ip| ip.to_canonical().is_loopback())
            // A name can be rebound to any address; an address literal cannot.
            || (self.open_listen
                && (address.is_some() || self.listen_name.get() == Some(&name)))
    }

    /// The status and reason when a request must not reach any API handler.
    pub(super) fn request_refusal(
        &self,
        request: &Request,
        method: &str,
        route: &str,
    ) -> Option<(u16, &'static str)> {
        let safe = matches!(method, "GET" | "HEAD" | "OPTIONS");
        if self.auth_required() {
            // Another site cannot add a bearer token. A browser adds cookies
            // and cached proxy credentials itself.
            let excused = bearer(request).is_some();
            return (!safe && !excused && !same_origin(request, true)).then_some((403, CROSS_SITE));
        }
        let loopback_peer = request
            .remote_addr()
            .is_some_and(|peer| peer.ip().to_canonical().is_loopback());
        if !self.open_listen && !loopback_peer {
            return Some((403, FOREIGN_PEER));
        }
        if !self.open_listen && forwarded(request) {
            return Some((403, PROXIED));
        }
        let mut hosts = request
            .headers()
            .iter()
            .filter(|header| header.field.equiv("Host"));
        match (hosts.next(), hosts.next()) {
            (Some(host), None) if self.open_host(host.value.as_str()) => {}
            _ => return Some((403, FOREIGN_HOST)),
        }
        // The model provider redirects the browser here from its own site. A
        // one-time state protects this route.
        let sign_in_redirect = method == "GET" && route == "/api/providers/oauth/callback";
        if !sign_in_redirect && !same_origin(request, false) {
            return Some((403, CROSS_SITE));
        }
        let has_body = request.body_length().is_some_and(|length| length > 0)
            || header(request, "Transfer-Encoding").is_some();
        if safe || !has_body {
            // A browser names the origin of every cross-site write, so the
            // check above covers writes without a body.
            return None;
        }
        let kind = header(request, "Content-Type")
            .and_then(|value| value.split(';').next())
            .map(str::trim)
            .unwrap_or_default();
        let upload = method == "POST"
            && route.trim_matches('/') == "api/messages"
            && kind.eq_ignore_ascii_case("multipart/form-data");
        (!upload && !kind.eq_ignore_ascii_case("application/json")).then_some((415, NOT_JSON))
    }
}
