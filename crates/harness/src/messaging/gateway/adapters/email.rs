use super::*;
use lettre::{
    message::{
        header::{HeaderName, HeaderValue},
        Mailbox as Address,
    },
    transport::smtp::{authentication::Credentials, SmtpTransportBuilder},
    Message, SmtpTransport, Transport,
};
use mailparse::{MailAddr, MailHeaderMap, ParsedMail};
use std::{net::TcpStream, time::Instant};

#[cfg(target_os = "linux")]
type TlsStream = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;
#[cfg(not(target_os = "linux"))]
type TlsStream = native_tls::TlsStream<TcpStream>;
type Imap = imap::Session<TlsStream>;

fn smtp_relay(config: &MailConfig, password: &str) -> Result<SmtpTransportBuilder, Failure> {
    // relay uses implicit TLS on port 465.
    Ok(SmtpTransport::relay(&config.smtp_host)
        .map_err(|_| Failure::Rejected)?
        .credentials(Credentials::new(config.address.clone(), password.into()))
        .timeout(Some(TIMEOUT)))
}

pub trait Mailbox: Send {
    fn poll(&mut self, cursor: Option<&str>) -> Result<Poll, Failure>;
}

pub struct Email {
    mailbox: Box<dyn Mailbox>,
    smtp: SmtpTransport,
    from: Address,
}

struct Inbox {
    host: String,
    address: String,
    password: String,
    next_poll: Instant,
    session: Option<Imap>,
}

impl Email {
    pub(in crate::messaging::gateway) fn new(
        config: &MailConfig,
        imap_pw: &str,
        smtp_pw: &str,
    ) -> Result<Self, Failure> {
        let from = config.address.parse().map_err(|_| Failure::Rejected)?;
        let smtp = smtp_relay(config, smtp_pw)?.build();
        let mailbox = Box::new(Inbox {
            host: config.imap_host.clone(),
            address: config.address.clone(),
            password: imap_pw.into(),
            next_poll: Instant::now(),
            session: None,
        });
        Ok(Self {
            mailbox,
            smtp,
            from,
        })
    }

    pub fn with_mailbox(mailbox: Box<dyn Mailbox>, smtp: SmtpTransport, from: Address) -> Self {
        Self {
            mailbox,
            smtp,
            from,
        }
    }
}

impl Adapter for Email {
    fn poll(&mut self, cursor: Option<&str>) -> Result<Poll, Failure> {
        self.mailbox.poll(cursor)
    }

    fn send(&mut self, m: &Delivery) -> Result<(), Failure> {
        let to: Address = m.route.parse().map_err(|_| Failure::Rejected)?;
        let body = if m.buttons.is_empty() {
            m.text.clone()
        } else {
            format!(
                "{}\n\nStart your reply with /key YOUR EMAIL KEY on the first line.",
                m.fallback()
            )
        };
        let msg = Message::builder()
            .from(self.from.clone())
            .to(to)
            .subject("Entropy")
            .raw_header(HeaderValue::new(
                HeaderName::new_from_ascii("Auto-Submitted".into()).expect("valid static header"),
                "auto-replied".into(),
            ))
            .message_id(Some(format!("<{}@entropy.invalid>", m.key)))
            .body(body)
            .map_err(|_| Failure::Rejected)?;
        self.smtp.send(&msg).map(|_| ()).map_err(|error| {
            if error.is_transient() {
                Failure::Retry(Duration::from_secs(30))
            } else if error.is_permanent() {
                Failure::Rejected
            } else {
                Failure::Unknown
            }
        })
    }
}

impl Inbox {
    fn connect(&self, port: u16) -> Result<Imap, Failure> {
        let stream = super::socket::timed_tcp(&self.host, port)?;
        let tls = imap_tls(&self.host, stream)?;
        let mut client = imap::Client::new(tls);
        client.read_greeting().map_err(|_| Failure::Rejected)?;
        client
            .login(&self.address, &self.password)
            .map_err(|_| Failure::Rejected)
    }

    fn fetch(&mut self, cursor: Option<&str>) -> Result<Poll, Failure> {
        if self.session.is_none() {
            self.session = Some(self.connect(993)?);
        }
        let session = self.session.as_mut().unwrap();
        let mailbox = session.examine("INBOX").map_err(|_| Failure::Rejected)?;
        let validity = mailbox.uid_validity.ok_or(Failure::Rejected)?;
        let Ok(since) = cursor
            .and_then(|cursor| cursor.split_once(':'))
            .filter(|(version, _)| version.parse::<u32>() == Ok(validity))
            .map(|(_, uid)| uid.parse::<u32>())
            .unwrap_or(Ok(0))
        else {
            return Err(Failure::Rejected);
        };
        if since == 0 {
            // A new connection does not process old emails.
            let next = mailbox.uid_next.ok_or(Failure::Rejected)?;
            return Ok(Poll {
                events: vec![],
                cursor: Some(format!("{validity}:{next}")),
            });
        }
        let mut ids: Vec<_> = session
            .uid_search(format!("UID {since}:*"))
            .map_err(|_| Failure::Rejected)?
            .into_iter()
            .filter(|id| *id >= since)
            .collect();
        ids.sort_unstable();
        let mut batch = Poll::default();
        for uid in ids.into_iter().take(20) {
            let res = session
                .uid_fetch(uid.to_string(), "(UID BODY.PEEK[]<0.65537>)")
                .map_err(|_| Failure::Rejected)?;
            if let Some(bytes) = res
                .iter()
                .next()
                .and_then(|item| item.body())
                .filter(|bytes| bytes.len() <= 65_536)
            {
                if let Some(item) = parse_mail(&format!("{validity}:{uid}"), bytes, &self.address) {
                    batch.events.push(item);
                }
            }
            batch.cursor = Some(format!("{validity}:{}", uid.saturating_add(1)));
        }
        Ok(batch)
    }
}

#[cfg(target_os = "linux")]
fn imap_tls(host: &str, mut stream: TcpStream) -> Result<TlsStream, Failure> {
    let name = rustls::pki_types::ServerName::try_from(host)
        .map_err(|_| Failure::Rejected)?
        .to_owned();
    let mut conn = rustls::ClientConnection::new(super::native_root_tls_config()?, name)
        .map_err(|_| Failure::Rejected)?;
    conn.complete_io(&mut stream)
        .map_err(|_| Failure::Rejected)?;
    Ok(rustls::StreamOwned::new(conn, stream))
}

#[cfg(not(target_os = "linux"))]
fn imap_tls(host: &str, stream: TcpStream) -> Result<TlsStream, Failure> {
    native_tls::TlsConnector::new()
        .map_err(|_| Failure::Rejected)?
        .connect(host, stream)
        .map_err(|_| Failure::Rejected)
}

impl Mailbox for Inbox {
    fn poll(&mut self, cursor: Option<&str>) -> Result<Poll, Failure> {
        if Instant::now() < self.next_poll {
            return Ok(Poll::default());
        }
        self.next_poll = Instant::now() + Duration::from_secs(10);
        let result = self.fetch(cursor);
        if result.is_err() {
            self.session = None;
        }
        result
    }
}

fn plain(part: &ParsedMail<'_>, depth: usize) -> Option<String> {
    if depth >= 8
        || part.get_content_disposition().disposition == mailparse::DispositionType::Attachment
    {
        return None;
    }
    if part.ctype.mimetype == "text/plain" {
        return part.get_body().ok();
    }
    if !part.ctype.mimetype.starts_with("multipart/") {
        return None;
    }
    part.subparts.iter().find_map(|p| plain(p, depth + 1))
}

fn parse_mail(uid: &str, bytes: &[u8], me: &str) -> Option<Inbound> {
    let mail = mailparse::parse_mail(bytes).ok()?;
    if mail
        .headers
        .get_first_value("Auto-Submitted")
        .is_some_and(|s| !s.eq_ignore_ascii_case("no"))
        || mail
            .headers
            .get_first_value("Precedence")
            .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "bulk" | "list" | "junk"))
        || mail.headers.get_first_header("List-Id").is_some()
    {
        return None;
    }
    let from = mail.headers.get_first_header("From")?;
    let addresses = mailparse::addrparse_header(from).ok()?;
    let [MailAddr::Single(address)] = addresses.as_slice() else {
        return None;
    };
    let (local, domain) = address.addr.rsplit_once('@')?;
    let user = format!("{local}@{}", domain.to_ascii_lowercase());
    if user.eq_ignore_ascii_case(me) || user.parse::<lettre::Address>().is_err() {
        return None;
    }
    let text = plain(&mail, 0)?;
    Some(Inbound {
        id: uid.into(),
        user: user.clone(),
        route: user,
        content: Input::Text(text),
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::messaging::gateway::adapters::tls_fixture::with_cert;
    use std::io::{BufRead, BufReader, Read, Write};

    fn reply<S: Read + Write>(peer: &mut BufReader<S>, text: &str) {
        peer.get_mut().write_all(text.as_bytes()).unwrap();
        peer.get_mut().flush().unwrap();
    }

    fn command(peer: &mut impl BufRead) -> String {
        let mut line = String::new();
        assert_ne!(peer.read_line(&mut line).unwrap(), 0);
        line
    }

    #[test]
    fn imap_tls_checks_native_roots_and_server_name() {
        with_cert("imap_tls_checks_native_roots_and_server_name", |fixture| {
            for (host, trusted) in fixture.hosts() {
                let (port, peer) = fixture.serve(|tls| {
                    let mut peer = BufReader::new(tls);
                    reply(&mut peer, "* OK fixture ready\r\n");
                    assert_eq!(
                        command(&mut peer),
                        "a1 LOGIN \"bot@example.test\" \"imap-fixture\"\r\n"
                    );
                    reply(&mut peer, "a1 OK login\r\n");
                    assert_eq!(command(&mut peer), "a2 EXAMINE \"INBOX\"\r\n");
                    reply(
                        &mut peer,
                        "* 0 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                         * OK [UIDNEXT 42] next\r\na2 OK [READ-ONLY] examine\r\n",
                    );
                });
                let inbox = Inbox {
                    host: host.into(),
                    address: "bot@example.test".into(),
                    password: "imap-fixture".into(),
                    next_poll: Instant::now(),
                    session: None,
                };
                let actual = inbox.connect(port);
                if trusted {
                    let mailbox = actual.unwrap().examine("INBOX").unwrap();
                    assert_eq!(
                        (mailbox.uid_validity, mailbox.uid_next),
                        (Some(7), Some(42))
                    );
                } else {
                    assert!(matches!(actual, Err(Failure::Rejected)));
                }
                assert_eq!(peer.join().unwrap().is_some(), trusted);
            }
        });
    }

    #[test]
    fn smtp_tls_checks_native_roots_and_server_name() {
        with_cert("smtp_tls_checks_native_roots_and_server_name", |fixture| {
            for (host, trusted) in fixture.hosts() {
                let (port, peer) = fixture.serve(|tls| {
                    let mut peer = BufReader::new(tls);
                    // The fixture speaks SMTP only after the TLS handshake (no STARTTLS).
                    reply(&mut peer, "220 loopback fixture\r\n");
                    assert!(command(&mut peer).starts_with("EHLO "));
                    reply(&mut peer, "250-loopback\r\n250 AUTH PLAIN\r\n");
                    assert_eq!(
                        command(&mut peer),
                        "AUTH PLAIN AGJvdEBleGFtcGxlLnRlc3QAc210cC1maXh0dXJl\r\n"
                    );
                    reply(&mut peer, "235 authenticated\r\n");
                    assert!(command(&mut peer).starts_with("MAIL FROM:<bot@example.test>"));
                    reply(&mut peer, "250 sender ok\r\n");
                    assert!(command(&mut peer).starts_with("RCPT TO:<user@example.test>"));
                    reply(&mut peer, "250 recipient ok\r\n");
                    assert_eq!(command(&mut peer), "DATA\r\n");
                    reply(&mut peer, "354 continue\r\n");
                    let mut mail = String::new();
                    loop {
                        let line = command(&mut peer);
                        if line == ".\r\n" {
                            break;
                        }
                        mail.push_str(&line);
                    }
                    reply(&mut peer, "250 saved\r\n");
                    assert_eq!(command(&mut peer), "QUIT\r\n");
                    reply(&mut peer, "221 bye\r\n");
                    mail
                });
                let config = MailConfig {
                    address: "bot@example.test".into(),
                    imap_host: host.into(),
                    smtp_host: host.into(),
                };
                let mut email = Email::new(&config, "imap-fixture", "smtp-fixture").unwrap();
                email.smtp = smtp_relay(&config, "smtp-fixture")
                    .unwrap()
                    .port(port)
                    .build();
                let result = email.send(&Delivery {
                    key: "smtp-tls-fixture".into(),
                    route: "user@example.test".into(),
                    text: "secure fixture message".into(),
                    buttons: vec![],
                });
                if trusted {
                    assert_eq!(result, Ok(()));
                    let mail = peer.join().unwrap().unwrap();
                    assert!(mail.contains("Message-ID: <smtp-tls-fixture@entropy.invalid>"));
                    assert!(mail.contains("secure fixture message"));
                } else {
                    assert_eq!(result, Err(Failure::Unknown));
                    assert!(peer.join().unwrap().is_none());
                }
            }
        });
    }
}
