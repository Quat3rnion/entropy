//! Raw JSON data messages to operator-approved HTTPS distributor origins.
use crate::{Delivery, DeliveryError};
use reqwest::{
    blocking::Client,
    dns::{Addrs, Name, Resolve, Resolving},
    Url,
};
use std::{
    collections::{BTreeMap, HashSet},
    io,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(a == 0
                || a >= 224
                || ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_documentation()
                || (a == 100 && (64..128).contains(&b))
                || (a == 198 && matches!(b, 18 | 19))
                || (a == 192 && ((b == 0 && c == 0) || (b == 88 && c == 99))))
        }
        IpAddr::V6(ip) => {
            // Global unicast only. Exclude special, documentation and
            // transition prefixes (including 6to4). This also denies mapped
            // and NAT64 literals before the connector can unwrap them.
            let [a, b, ..] = ip.segments();
            (0x2000..0x4000).contains(&a)
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
                && a != 0x2002
                && !(a == 0x3fff && b < 0x1000)
        }
    }
}

fn checked_addrs(addrs: impl Iterator<Item = SocketAddr>) -> io::Result<Addrs> {
    let addrs: Vec<_> = addrs.take(65).collect();
    if addrs.is_empty() || addrs.len() > 64 || addrs.iter().any(|addr| !public(addr.ip())) {
        return Err(io::Error::other("Distributor address not permitted."));
    }
    Ok(Box::new(addrs.into_iter()))
}

struct PublicDns;
impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            // Return this exact snapshot to the connector; no second lookup.
            let addrs = tokio::net::lookup_host((name.as_str(), 0)).await?;
            Ok(checked_addrs(addrs)?)
        })
    }
}

fn endpoint(input: &str) -> Option<Url> {
    if !input.starts_with("https://")
        || !input.is_ascii()
        || input.bytes().any(|b| b <= b' ' || b == 127 || b == b'\\')
    {
        return None;
    }
    let authority = input["https://".len()..].split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains(['@', '*']) {
        return None;
    }
    let url = Url::parse(input).ok()?;
    let host = url.host_str()?.trim_matches(['[', ']']);
    if url.fragment().is_some() || host.parse::<IpAddr>().is_ok_and(|ip| !public(ip)) {
        return None;
    }
    Some(url)
}

pub struct UnifiedPush {
    origins: HashSet<String>,
    client: Client,
}

impl UnifiedPush {
    pub fn new(origins: &str) -> Result<Self, &'static str> {
        let mut allowed = HashSet::new();
        for origin in origins.split(',').map(str::trim) {
            let url = endpoint(origin).ok_or("Invalid UnifiedPush origin.")?;
            let authority = origin.strip_prefix("https://").ok_or("Expected HTTPS.")?;
            if authority
                .strip_suffix('/')
                .unwrap_or(authority)
                .contains(['/', '?', '#'])
            {
                return Err("Expected a UnifiedPush origin, not an endpoint.");
            }
            allowed.insert(url.origin().ascii_serialization());
        }
        let client = Self::client_builder()
            .build()
            .map_err(|_| "Cannot initialize UnifiedPush.")?;
        Ok(Self {
            origins: allowed,
            client,
        })
    }

    fn client_builder() -> reqwest::blocking::ClientBuilder {
        Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .dns_resolver(Arc::new(PublicDns))
            .http1_only()
            .http1_max_headers(32)
            .pool_max_idle_per_host(0)
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(8))
    }

    fn allowed(&self, token: &str) -> Option<Url> {
        endpoint(token).filter(|url| self.origins.contains(&url.origin().ascii_serialization()))
    }
    fn post(&self, url: Url, data: &BTreeMap<String, String>) -> Result<(), DeliveryError> {
        let response = self
            .client
            .post(url)
            .header("TTL", "60")
            .json(data)
            .send()
            .map_err(|_| DeliveryError::Retryable)?;
        // Only headers are required. Never collect or expose a response body.
        match response.status().as_u16() {
            200..=299 => Ok(()),
            404 | 410 => Err(DeliveryError::Unregistered),
            408 | 429 | 500..=599 => Err(DeliveryError::Retryable),
            _ => Err(DeliveryError::Rejected),
        }
    }
}

impl Delivery for UnifiedPush {
    fn accepts(&self, token: &str) -> bool {
        self.allowed(token).is_some()
    }

    fn send(&self, token: &str, data: &BTreeMap<String, String>) -> Result<(), DeliveryError> {
        self.post(self.allowed(token).ok_or(DeliveryError::Rejected)?, data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distributor_receives_raw_json_and_redirects_are_terminal() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("http://{}/path?key=abc", server.server_addr())).unwrap();
        let push = UnifiedPush {
            origins: HashSet::new(),
            // Local wire fixture only; production always requires TLS.
            client: UnifiedPush::client_builder()
                .https_only(false)
                .build()
                .unwrap(),
        };
        let worker = std::thread::spawn(move || {
            let mut req = server.recv().unwrap();
            assert_eq!(req.method(), &tiny_http::Method::Post);
            assert_eq!(req.url(), "/path?key=abc");
            let mut body = String::new();
            req.as_reader().read_to_string(&mut body).unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&body).unwrap(),
                serde_json::json!({"kind":"wake","binding_id":"opaque"})
            );
            req.respond(
                tiny_http::Response::empty(307)
                    .with_header(tiny_http::Header::from_bytes("Location", "/elsewhere").unwrap()),
            )
            .unwrap();
            assert!(server
                .recv_timeout(Duration::from_millis(200))
                .unwrap()
                .is_none());
        });
        let message = BTreeMap::from([
            ("kind".into(), "wake".into()),
            ("binding_id".into(), "opaque".into()),
        ]);
        assert_eq!(push.post(url, &message), Err(DeliveryError::Rejected));
        worker.join().unwrap();
    }
    #[test]
    fn resolver_returns_only_the_checked_snapshot() {
        let good: SocketAddr = "1.1.1.1:0".parse().unwrap();
        assert_eq!(
            checked_addrs([good].into_iter())
                .unwrap()
                .collect::<Vec<_>>(),
            [good]
        );
        for ip in [
            "100.64.0.1",
            "198.18.0.1",
            "192.0.2.1",
            "::ffff:10.0.0.1",
            "64:ff9b::1",
            "2002:7f00:1::1",
            "::",
            "ff00::1",
            "3fff::1",
        ] {
            assert!(
                checked_addrs([good, SocketAddr::new(ip.parse().unwrap(), 0)].into_iter()).is_err()
            );
        }
    }
}
