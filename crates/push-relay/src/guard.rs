//! Bounds each request before the HTTP library reads it.
//!
//! tiny_http allocates the declared rest of an unread body and reads bodies
//! without a deadline. The guard owns the public listener, reads one request
//! within fixed limits and sends a rewritten copy to tiny_http over a Unix
//! socket in a private directory. Each connection carries one request.

use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::relay::RelayHttp;

const SOURCE_HEADER: &str = "X-Relay-Source";
const MAX_HEAD_BYTES: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 256;
const WORKERS: usize = 4;
/// Time to receive one complete request, and to send its answer.
const CLIENT_DEADLINE: Duration = Duration::from_secs(10);
const RELAY_DEADLINE: Duration = Duration::from_secs(60);
const MAX_DISCARD_BYTES: usize = 64 * 1024;

/// Serve the relay on `listener`. `socket_dir` is created for this user only.
pub fn serve(listener: TcpListener, relay: Arc<RelayHttp>, socket_dir: &Path) -> io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(socket_dir)?;
    fs::set_permissions(socket_dir, Permissions::from_mode(0o700))?;
    let socket = socket_dir.join("http");
    match fs::remove_file(&socket) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let server = Arc::new(tiny_http::Server::http_unix(&socket).map_err(io::Error::other)?);
    for _ in 0..WORKERS {
        let (server, relay) = (Arc::clone(&server), Arc::clone(&relay));
        std::thread::spawn(move || {
            let _exit = ExitOnPanic;
            for request in server.incoming_requests() {
                // Only this user can reach the socket, so the header is ours.
                let source = request
                    .headers()
                    .iter()
                    .find(|header| header.field.equiv(SOURCE_HEADER))
                    .map(|header| header.value.as_str().to_string())
                    .unwrap_or_else(|| "unknown".to_string());
                if relay.handle_from(request, &source).is_err() {
                    eprintln!("Relay response failed.");
                }
            }
        });
    }
    let max_body = relay.max_body_bytes();
    let trusted: Arc<[IpAddr]> = relay.trusted_proxies().into();
    let open = Arc::new(AtomicUsize::new(0));
    for client in listener.incoming() {
        let Ok(client) = client else {
            // For example, no free file descriptor. Do not spin.
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        if open.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
            open.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        let slot = Slot(Arc::clone(&open));
        let socket = socket.clone();
        let trusted = Arc::clone(&trusted);
        // A failed spawn drops the closure, which closes the connection.
        let _ = std::thread::Builder::new().spawn(move || {
            let _slot = slot;
            let _ = forward(client, &socket, max_body, &trusted);
        });
    }
    Ok(())
}

/// A lost worker must end the process, so that the service manager restarts it.
struct ExitOnPanic;

impl Drop for ExitOnPanic {
    fn drop(&mut self) {
        if std::thread::panicking() {
            std::process::exit(101);
        }
    }
}

struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Head {
    method: String,
    target: String,
    length: usize,
    expects_continue: bool,
    /// The last `X-Forwarded-For` address: the one that the nearest proxy added.
    forwarded: Option<IpAddr>,
}

/// A refusal: the status line text and the error code.
type Refusal = (&'static str, &'static str);

const BAD_REQUEST: Refusal = ("400 Bad Request", "bad_request");
const TOO_LARGE: Refusal = ("413 Payload Too Large", "payload_too_large");

fn request_line(line: &str) -> Option<(&str, &str)> {
    let mut parts = line.split(' ');
    let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
    let valid = parts.next().is_none()
        && !method.is_empty()
        && method.bytes().all(|b| b.is_ascii_uppercase())
        && target.starts_with('/')
        && target.bytes().all(|b| b.is_ascii_graphic())
        && matches!(version, "HTTP/1.0" | "HTTP/1.1");
    valid.then_some((method, target))
}

/// An address as a proxy writes it: with or without a port or brackets.
fn address(value: &str) -> Option<IpAddr> {
    let bare = value
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(value);
    bare.parse()
        .ok()
        .or_else(|| value.parse::<SocketAddr>().ok().map(|a| a.ip()))
}

/// Parse a head without its final empty line.
fn parse_head(head: &[u8], max_body: usize) -> Result<Head, Refusal> {
    let head = std::str::from_utf8(head).map_err(|_| BAD_REQUEST)?;
    let mut lines = head.split("\r\n");
    let (method, target) = lines.next().and_then(request_line).ok_or(BAD_REQUEST)?;
    let mut length = None;
    let mut expects_continue = false;
    let mut forwarded = None;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(BAD_REQUEST)?;
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_graphic())
            || line.contains(['\r', '\n'])
        {
            return Err(BAD_REQUEST);
        }
        let value = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("content-length") {
            if length.is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(BAD_REQUEST);
            }
            // A number too large for the type is also too large for the relay.
            length = Some(value.parse().unwrap_or(usize::MAX));
        } else if name.eq_ignore_ascii_case("x-forwarded-for") {
            let last = value.rsplit(',').next().unwrap_or(value);
            forwarded = address(last.trim_matches([' ', '\t']));
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(("411 Length Required", "length_required"));
        } else if name.eq_ignore_ascii_case("expect") {
            if !value.eq_ignore_ascii_case("100-continue") {
                return Err(("417 Expectation Failed", "expectation_failed"));
            }
            expects_continue = true;
        }
    }
    let length = length.unwrap_or(0);
    if length > max_body {
        return Err(TOO_LARGE);
    }
    Ok(Head {
        method: method.to_string(),
        target: target.to_string(),
        length,
        expects_continue,
        forwarded,
    })
}

/// Read more bytes into `buffer`, before `deadline`.
fn fill(client: &mut TcpStream, buffer: &mut Vec<u8>, deadline: Instant) -> io::Result<()> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    client.set_read_timeout(Some(left))?;
    let mut chunk = [0u8; 4096];
    match client.read(&mut chunk)? {
        0 => Err(io::ErrorKind::UnexpectedEof.into()),
        read => {
            buffer.extend_from_slice(&chunk[..read]);
            Ok(())
        }
    }
}

fn refuse(mut client: TcpStream, (status, code): Refusal, target: &str) -> io::Result<()> {
    let body = format!(r#"{{"error":"{code}"}}"#);
    let cors = if RelayHttp::is_install_path(target) {
        "Access-Control-Allow-Origin: *\r\nCache-Control: no-store\r\n"
    } else {
        ""
    };
    write!(
        client,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{cors}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    // Closing with unread input can reset the connection before the client
    // reads the answer. Discard a bounded amount first.
    client.shutdown(Shutdown::Write)?;
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut discarded = Vec::new();
    while discarded.len() < MAX_DISCARD_BYTES {
        fill(&mut client, &mut discarded, deadline)?;
    }
    Ok(())
}

fn forward(
    mut client: TcpStream,
    socket: &Path,
    max_body: usize,
    trusted: &[IpAddr],
) -> io::Result<()> {
    client.set_write_timeout(Some(CLIENT_DEADLINE))?;
    let peer: IpAddr = client.peer_addr()?.ip();
    let deadline = Instant::now() + CLIENT_DEADLINE;
    let mut input = Vec::new();
    let end = loop {
        if let Some(end) = input.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        if input.len() >= MAX_HEAD_BYTES {
            let refusal = ("431 Request Header Fields Too Large", "headers_too_large");
            return refuse(client, refusal, "");
        }
        fill(&mut client, &mut input, deadline)?;
    };
    let head = match parse_head(&input[..end], max_body) {
        Ok(head) => head,
        Err(refusal) => {
            let line = input[..end].split(|b| *b == b'\r').next().unwrap_or(&[]);
            let target = std::str::from_utf8(line)
                .ok()
                .and_then(request_line)
                .map_or("", |(_, target)| target);
            return refuse(client, refusal, target);
        }
    };
    let mut body = input.split_off(end + 4);
    if head.expects_continue && body.len() < head.length {
        client.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    while body.len() < head.length {
        fill(&mut client, &mut body, deadline)?;
    }
    body.truncate(head.length);

    let source = match head.forwarded {
        Some(client) if trusted.contains(&peer) => client,
        _ => peer,
    };
    let mut relay = UnixStream::connect(socket)?;
    relay.set_read_timeout(Some(RELAY_DEADLINE))?;
    relay.set_write_timeout(Some(RELAY_DEADLINE))?;
    write!(
        relay,
        "{} {} HTTP/1.1\r\nHost: relay\r\n{SOURCE_HEADER}: {source}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        head.method, head.target, head.length
    )?;
    relay.write_all(&body)?;
    let mut answer = Vec::new();
    relay.read_to_end(&mut answer)?;
    let status_end = answer
        .windows(2)
        .position(|w| w == b"\r\n")
        .ok_or(io::ErrorKind::InvalidData)?
        + 2;
    client.write_all(&answer[..status_end])?;
    client.write_all(b"Connection: close\r\n")?;
    client.write_all(&answer[status_end..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forwarded_address_can_have_a_port() {
        for (value, address) in [
            ("198.51.100.7", "198.51.100.7"),
            ("10.0.0.1, 198.51.100.7:52114", "198.51.100.7"),
            ("[2001:db8::1]:443", "2001:db8::1"),
            ("[2001:db8::1]", "2001:db8::1"),
            ("2001:db8::1", "2001:db8::1"),
        ] {
            let head = format!("GET / HTTP/1.1\r\nX-Forwarded-For: {value}");
            let Ok(head) = parse_head(head.as_bytes(), 0) else {
                panic!("{value} was refused");
            };
            assert_eq!(head.forwarded, address.parse().ok(), "{value}");
        }
    }
}
