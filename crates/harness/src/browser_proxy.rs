//! Chromium's mandatory HTTP/CONNECT proxy. Resolve and validate every
//! address before dialing the numeric address, so Chromium cannot resolve a
//! validated name a second time. Redirects and subresources follow the same
//! route as the initial page.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use url::{Host, Url};

pub(crate) fn parse_web_url(input: &str) -> Result<Url, String> {
    let url = Url::parse(input).map_err(|_| "browser allows only http and https URLs")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("browser allows only http and https URLs without embedded credentials".into());
    }
    Ok(url)
}

pub(crate) fn authority(url: &Url) -> String {
    let port = url.port_or_known_default().expect("web URL port");
    match url.host().expect("web URL host") {
        Host::Domain(host) => format!("{}:{port}", host.trim_end_matches('.')),
        host => format!("{host}:{port}"),
    }
}

pub(crate) fn validate_allowlist(entries: &[String]) -> Result<(), String> {
    if entries.len() > 64 {
        return Err("browser allowlist supports up to 64 host:port entries".into());
    }
    for entry in entries {
        let url = parse_web_url(&format!("http://{entry}"))?;
        if entry.len() > 300 || !authority(&url).eq_ignore_ascii_case(entry) {
            return Err("browser allowlist entries must have the form host:port".into());
        }
    }
    Ok(())
}

fn nonpublic(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, _, _] = ip.octets();
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_documentation()
                || a == 0
                || a >= 224
                || (a == 100 && (64..=127).contains(&b))
                || (a == 198 && (18..=19).contains(&b))
        }
        IpAddr::V6(ip) => {
            let [first, second, ..] = ip.segments();
            // Exclude non-global addresses plus transition/tunneling ranges.
            first & 0xe000 != 0x2000
                || first == 0x2002
                || (first == 0x2001 && second < 0x0200)
                || (first == 0x2001 && second == 0x0db8)
        }
    }
}

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Destinations {
    pub allowlist: Vec<String>,
    pub controller: Option<SocketAddr>,
}

impl Destinations {
    pub fn check_url(&self, raw_url: &str) -> Result<(), String> {
        self.resolve(&parse_web_url(raw_url)?).map(|_| ())
    }

    /// Bind reqwest resolution to the checked IPs, and do not follow
    /// redirects or system proxy configuration with operator credentials.
    pub fn client(
        &self,
        raw_url: &str,
        timeout: Duration,
    ) -> Result<reqwest::blocking::Client, String> {
        let url = parse_web_url(raw_url)?;
        let addresses = self.resolve(&url)?;
        let mut client = reqwest::blocking::Client::builder()
            .timeout(timeout)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none());
        if let Some(Host::Domain(host)) = url.host() {
            client = client.resolve_to_addrs(host, &addresses);
        }
        client.build().map_err(|err| err.to_string())
    }

    pub fn async_client(&self, url: &Url, timeout: Duration) -> Result<reqwest::Client, String> {
        let addresses = self.resolve(url)?;
        let mut client = reqwest::Client::builder()
            .timeout(timeout)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none());
        if let Some(Host::Domain(host)) = url.host() {
            client = client.resolve_to_addrs(host, &addresses);
        }
        client.build().map_err(|err| err.to_string())
    }

    fn resolve(&self, url: &Url) -> Result<Vec<SocketAddr>, String> {
        let port = url.port_or_known_default().expect("web URL port");
        let host = url.host().expect("web URL host");
        let key = authority(url);
        let allowed = self
            .allowlist
            .iter()
            .any(|entry| entry.eq_ignore_ascii_case(&key));
        let ips = match host {
            Host::Ipv4(ip) => vec![SocketAddr::new(ip.into(), port)],
            Host::Ipv6(ip) => vec![SocketAddr::new(ip.into(), port)],
            Host::Domain(name) => (name, port)
                .to_socket_addrs()
                .map_err(|_| format!("browser could not resolve {key}"))?
                .collect::<Vec<_>>(),
        };
        if ips.is_empty() {
            return Err(format!("browser could not resolve {key}"));
        }
        for addr in &ips {
            if self.controller.is_some_and(|listener| {
                listener.port() == port
                    && (listener.ip().is_unspecified()
                        || listener.ip().to_canonical() == addr.ip().to_canonical())
            }) {
                return Err(format!("browser blocked controller destination {key}"));
            }
            if !allowed && nonpublic(addr.ip()) {
                return Err(format!("browser blocked non-public destination {key}"));
            }
        }
        Ok(ips)
    }
}

pub(crate) struct Proxy {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    blocked: Arc<Mutex<Option<String>>>,
    listener: Option<JoinHandle<()>>,
}

impl Proxy {
    pub fn start(destinations: Destinations) -> io::Result<Self> {
        let socket = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        let address = socket.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_listener = stop.clone();
        let blocked = Arc::new(Mutex::new(None));
        let blocked_listener = blocked.clone();
        let count = Arc::new(AtomicUsize::new(0));
        let listener = thread::Builder::new()
            .name("entropy-browser-proxy".into())
            .spawn(move || {
                for stream in socket.incoming() {
                    if stop_listener.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    if count.load(Ordering::Relaxed) >= 32 {
                        continue;
                    }
                    let count = count.clone();
                    let blocked = blocked_listener.clone();
                    let destinations = destinations.clone();
                    count.fetch_add(1, Ordering::Relaxed);
                    let count_worker = count.clone();
                    if thread::Builder::new()
                        .spawn(move || {
                            let _ = forward(stream, &destinations, &blocked);
                            count_worker.fetch_sub(1, Ordering::Relaxed);
                        })
                        .is_err()
                    {
                        count.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            })?;
        Ok(Self {
            address,
            stop,
            blocked,
            listener: Some(listener),
        })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn take_blocked(&self) -> Option<String> {
        self.blocked.lock().ok()?.take()
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_millis(500));
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid browser proxy request")
}

fn forward(
    source: TcpStream,
    policy: &Destinations,
    blocked: &Mutex<Option<String>>,
) -> io::Result<()> {
    let timeout = Some(Duration::from_secs(25));
    source.set_read_timeout(timeout)?;
    source.set_write_timeout(timeout)?;
    let mut reader = BufReader::new(source);
    let mut headers = Vec::new();
    let mut request_line = String::new();
    let (method, url);
    {
        let mut limited = (&mut reader).take(64 * 1024);
        limited.read_line(&mut request_line)?;
        let mut parts = request_line.split_ascii_whitespace();
        method = parts.next().ok_or_else(invalid)?;
        let target = parts.next().ok_or_else(invalid)?;
        if parts.next() != Some("HTTP/1.1") || parts.next().is_some() {
            return Err(invalid());
        }
        url = if method == "CONNECT" {
            let url = parse_web_url(&format!("https://{target}")).map_err(|_| invalid())?;
            if !authority(&url).eq_ignore_ascii_case(target) {
                return Err(invalid());
            }
            url
        } else {
            let url = parse_web_url(target).map_err(|_| invalid())?;
            if url.scheme() != "http" {
                return Err(invalid());
            }
            url
        };
        loop {
            let mut line = Vec::new();
            if limited.read_until(b'\n', &mut line)? == 0 || !line.ends_with(b"\r\n") {
                return Err(invalid());
            }
            if line == b"\r\n" {
                break;
            }
            let sep = line
                .iter()
                .position(|&byte| byte == b':')
                .ok_or_else(invalid)?;
            let name = &line[..sep];
            if ![
                &b"host"[..],
                b"connection",
                b"proxy-connection",
                b"proxy-authorization",
                b"upgrade",
            ]
            .iter()
            .any(|field| name.eq_ignore_ascii_case(field))
            {
                headers.extend(line);
            }
        }
    }
    let addresses = match policy.resolve(&url) {
        Ok(addresses) => addresses,
        Err(err) => {
            if let Ok(mut saved) = blocked.lock() {
                *saved = Some(err);
            }
            // Closing without an HTTP page makes CDP report a navigation
            // error rather than interpreting a proxy denial as a loaded page.
            return Ok(());
        }
    };
    let mut upstream = addresses
        .iter()
        .take(8)
        .find_map(|address| TcpStream::connect_timeout(address, Duration::from_secs(2)).ok())
        .ok_or_else(|| io::Error::other("browser proxy could not connect"))?;
    upstream.set_read_timeout(timeout)?;
    upstream.set_write_timeout(timeout)?;
    if method == "CONNECT" {
        reader
            .get_mut()
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
    } else {
        let target = &url[url::Position::BeforePath..url::Position::AfterQuery];
        write!(
            upstream,
            "{method} {target} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
            authority(&url)
        )?;
        upstream.write_all(&headers)?;
        upstream.write_all(b"\r\n")?;
    }
    upstream.write_all(reader.buffer())?;
    let mut source = reader.into_inner();
    let mut source_reader = source.try_clone()?;
    let mut up_writer = upstream.try_clone()?;
    thread::scope(|scope| {
        scope.spawn(move || {
            let _ = io::copy(&mut source_reader, &mut up_writer);
            let _ = up_writer.shutdown(Shutdown::Write);
        });
        let _ = io::copy(&mut upstream, &mut source);
        let _ = source.shutdown(Shutdown::Both);
    });
    Ok(())
}
