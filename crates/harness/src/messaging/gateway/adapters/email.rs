use super::*;
use lettre::{
    message::{
        header::{HeaderName, HeaderValue},
        Mailbox as Address,
    },
    transport::smtp::authentication::Credentials,
    Message, SmtpTransport, Transport,
};
use mailparse::{MailAddr, MailHeaderMap, ParsedMail};
use std::{net::TcpStream, time::Instant};

type Imap = imap::Session<native_tls::TlsStream<TcpStream>>;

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
        let smtp = SmtpTransport::relay(&config.smtp_host)
            .map_err(|_| Failure::Rejected)?
            .credentials(Credentials::new(config.address.clone(), smtp_pw.into()))
            .timeout(Some(TIMEOUT))
            .build();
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
    fn connect(&self) -> Result<Imap, Failure> {
        let stream = super::socket::timed_tcp(&self.host, 993)?;
        let tls = native_tls::TlsConnector::new()
            .map_err(|_| Failure::Rejected)?
            .connect(&self.host, stream)
            .map_err(|_| Failure::Rejected)?;
        let mut client = imap::Client::new(tls);
        client.read_greeting().map_err(|_| Failure::Rejected)?;
        client
            .login(&self.address, &self.password)
            .map_err(|_| Failure::Rejected)
    }

    fn fetch(&mut self, cursor: Option<&str>) -> Result<Poll, Failure> {
        if self.session.is_none() {
            self.session = Some(self.connect()?);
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
