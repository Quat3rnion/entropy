use super::*;
use std::{
    net::{TcpStream, ToSocketAddrs},
    time::Instant,
};
use tungstenite::{
    client_tls_with_config, protocol::WebSocketConfig, stream::MaybeTlsStream, Error, Message,
    WebSocket,
};

type Wire = WebSocket<MaybeTlsStream<TcpStream>>;

pub(super) fn timed_tcp(host: &str, port: u16) -> Result<TcpStream, Failure> {
    let stream = (host, port)
        .to_socket_addrs()
        .map_err(|_| Failure::Rejected)?
        .take(4)
        .find_map(|address| TcpStream::connect_timeout(&address, Duration::from_secs(3)).ok())
        .ok_or(Failure::Retry(Duration::from_secs(2)))?;
    stream
        .set_read_timeout(Some(TIMEOUT))
        .map_err(|_| Failure::Rejected)?;
    stream
        .set_write_timeout(Some(TIMEOUT))
        .map_err(|_| Failure::Rejected)?;
    Ok(stream)
}

fn socket(url: &str, local: bool, allowed: impl FnOnce(&str) -> bool) -> Result<Wire, Failure> {
    let parsed = url::Url::parse(url).map_err(|_| Failure::Rejected)?;
    let scheme_ok = if local {
        parsed.scheme() == "ws" && parsed.host_str() == Some("127.0.0.1")
    } else {
        parsed.scheme() == "wss"
            && parsed.host_str().is_some_and(allowed)
            && parsed.port_or_known_default() == Some(443)
    };
    let host = parsed.host_str().ok_or(Failure::Rejected)?;
    if !scheme_ok || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(Failure::Rejected);
    }
    let stream = timed_tcp(
        host,
        parsed.port_or_known_default().ok_or(Failure::Rejected)?,
    )?;
    websocket(url, stream, !local)
}

fn websocket(url: &str, stream: TcpStream, tls: bool) -> Result<Wire, Failure> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(1_000_000))
        .max_frame_size(Some(1_000_000));
    #[cfg(target_os = "linux")]
    let connector = if tls {
        Some(tungstenite::Connector::Rustls(
            super::native_root_tls_config()?,
        ))
    } else {
        Some(tungstenite::Connector::Plain)
    };
    #[cfg(not(target_os = "linux"))]
    let connector = {
        let _ = tls;
        None
    };
    let (mut ws, _) = client_tls_with_config(url, stream, Some(config), connector)
        .map_err(|_| Failure::Rejected)?;
    let stream = match ws.get_mut() {
        MaybeTlsStream::Plain(s) => s,
        #[cfg(target_os = "linux")]
        MaybeTlsStream::Rustls(s) => s.get_mut(),
        #[cfg(not(target_os = "linux"))]
        MaybeTlsStream::NativeTls(s) => s.get_mut(),
        _ => return Err(Failure::Rejected),
    };
    stream
        .set_read_timeout(Some(Duration::from_millis(300)))
        .map_err(|_| Failure::Rejected)?;
    Ok(ws)
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn wss_checks_native_roots_and_server_name() {
    use super::tls_fixture::with_cert;

    with_cert("wss_checks_native_roots_and_server_name", |fixture| {
        for (host, trusted) in fixture.hosts() {
            let (port, peer) = fixture.serve(|tls| {
                tungstenite::accept(tls)
                    .unwrap()
                    .send(Message::Text(r#"{"event":"ready"}"#.into()))
                    .unwrap();
            });
            let actual = websocket(
                &format!("wss://{host}/events"),
                timed_tcp("127.0.0.1", port).unwrap(),
                true,
            );
            if trusted {
                let mut ws = actual.unwrap();
                assert_eq!(read(&mut ws), Ok(Some(json!({"event":"ready"}))));
                let MaybeTlsStream::Rustls(tls) = ws.get_ref() else {
                    panic!("expected a rustls WebSocket");
                };
                assert_eq!(
                    tls.get_ref().read_timeout().unwrap(),
                    Some(Duration::from_millis(300))
                );
                assert_eq!(tls.get_ref().write_timeout().unwrap(), Some(TIMEOUT));
            } else {
                assert!(matches!(actual, Err(Failure::Rejected)));
            }
            assert_eq!(peer.join().unwrap().is_some(), trusted);
        }
    });
}

fn write(ws: &mut Wire, value: Value) -> Result<(), Failure> {
    ws.send(Message::Text(value.to_string().into()))
        .map_err(|_| Failure::Unknown)
}

fn read(ws: &mut Wire) -> Result<Option<Value>, Failure> {
    match ws.read() {
        Ok(Message::Text(text)) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|_| Failure::Rejected),
        Ok(Message::Close(_)) => Err(Failure::Unknown),
        Ok(Message::Ping(_)) => ws.flush().map(|()| None).map_err(|_| Failure::Unknown),
        Ok(_) => Ok(None),
        Err(Error::Io(err))
            if matches!(
                err.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) =>
        {
            Ok(None)
        }
        Err(_) => Err(Failure::Unknown),
    }
}

pub struct Discord {
    client: Client,
    base: String,
    token: String,
    ws: Option<Wire>,
    resume: Option<(String, String)>,
    seq: Option<u64>,
    heartbeat: Option<(Instant, Duration)>,
    waiting_ack: bool,
    ready: bool,
    started: Option<Instant>,
}

impl Discord {
    pub fn new(origin: &str, token: &str) -> Result<Self, Failure> {
        Ok(Self {
            client: client()?,
            base: origin.trim_end_matches('/').into(),
            token: token.into(),
            ws: None,
            resume: None,
            seq: None,
            heartbeat: None,
            waiting_ack: false,
            ready: false,
            started: None,
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> RequestBuilder {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Ok(mut value) =
            reqwest::header::HeaderValue::from_str(&format!("Bot {}", self.token))
        {
            value.set_sensitive(true);
            headers.insert(reqwest::header::AUTHORIZATION, value);
        }
        self.client
            .request(method, format!("{}{path}", self.base))
            .headers(headers)
    }

    fn connect(&mut self) -> Result<(), Failure> {
        let url = if let Some((base, _)) = &self.resume {
            base.clone()
        } else {
            let data = http(self.request(reqwest::Method::GET, "/gateway/bot"))?;
            data["url"].as_str().ok_or(Failure::Rejected)?.to_string()
        };
        let endpoint = format!("{}/?v=10&encoding=json", url.trim_end_matches('/'));
        self.ws = Some(socket(&endpoint, false, |host| {
            host == "gateway.discord.gg" || host.ends_with(".discord.gg")
        })?);
        self.heartbeat = None;
        self.waiting_ack = false;
        self.ready = false;
        self.started = Some(Instant::now());
        Ok(())
    }

    fn listen(&mut self) -> Result<Poll, Failure> {
        if self.ws.is_none() {
            self.connect()?;
        }
        if !self.ready
            && self
                .started
                .is_some_and(|started| started.elapsed() > TIMEOUT)
        {
            return Err(Failure::Unknown);
        }
        let ws = self.ws.as_mut().unwrap();
        if let Some((at, interval)) = self.heartbeat {
            if Instant::now() >= at {
                if self.waiting_ack {
                    return Err(Failure::Unknown);
                }
                write(ws, json!({"op":1,"d":self.seq}))?;
                self.heartbeat = Some((Instant::now() + interval, interval));
                self.waiting_ack = true;
            }
        }
        let mut events = Vec::new();
        // Drain a bounded batch so an event burst cannot starve delivery.
        for _ in 0..64 {
            let Some(frame) = read(ws)? else { break };
            let data = &frame["d"];
            match frame["op"].as_u64() {
                Some(10) => {
                    let ms = data["heartbeat_interval"]
                        .as_u64()
                        .filter(|n| (100..=300_000).contains(n))
                        .ok_or(Failure::Rejected)?;
                    let interval = Duration::from_millis(ms);
                    self.heartbeat = Some((Instant::now() + interval, interval));
                    let identify = if let Some((_, session)) = &self.resume {
                        json!({"op":6,"d":{"token":self.token,"session_id":session,"seq":self.seq}})
                    } else {
                        // DIRECT_MESSAGES; message content is available in DMs.
                        json!({"op":2,"d":{"token":self.token,"intents":4096,
                            "properties":{"os":"linux","browser":"Entropy","device":"Entropy"}}})
                    };
                    write(ws, identify)?;
                }
                Some(0) => {
                    self.seq = frame["s"].as_u64().or(self.seq);
                    match frame["t"].as_str() {
                        Some("READY") => {
                            self.ready = true;
                            self.resume = data["resume_gateway_url"]
                                .as_str()
                                .zip(data["session_id"].as_str())
                                .map(|(url, session)| (url.into(), session.into()));
                        }
                        Some("RESUMED") => self.ready = true,
                        Some("MESSAGE_CREATE")
                            if self.ready
                                && data["guild_id"].is_null()
                                && data["author"]["bot"] != true =>
                        {
                            if let Some((id, user, route)) = identifiers(
                                data["id"].as_str(),
                                data["author"]["id"].as_str(),
                                data["channel_id"].as_str(),
                            ) {
                                if let Some(text) = data["content"]
                                    .as_str()
                                    .filter(|text| !text.trim().is_empty())
                                {
                                    events.push(Inbound {
                                        id,
                                        user,
                                        route,
                                        content: Input::Text(text.into()),
                                    });
                                }
                            }
                        }
                        Some("INTERACTION_CREATE")
                            if self.ready
                                && data["guild_id"].is_null()
                                && data["type"] == 3
                                && data["channel"]["type"] == 1 =>
                        {
                            if let Some((id, user, route)) = identifiers(
                                data["id"].as_str(),
                                data["user"]["id"].as_str(),
                                data["channel_id"].as_str(),
                            ) {
                                if let Some(code) = data["data"]["custom_id"].as_str() {
                                    if let Some(token) = data["token"].as_str().filter(|token| {
                                        token.bytes().all(|c| {
                                            c.is_ascii_alphanumeric()
                                                || matches!(c, b'-' | b'_' | b'.')
                                        })
                                    }) {
                                        let _ = http(
                                            self.client
                                                .post(format!(
                                                    "{}/interactions/{id}/{token}/callback",
                                                    self.base
                                                ))
                                                .json(&json!({"type":6})),
                                        );
                                    }
                                    events.push(Inbound {
                                        id,
                                        user,
                                        route,
                                        content: Input::Button(code.into()),
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Some(1) => write(ws, json!({"op":1,"d":self.seq}))?,
                Some(7) => return Err(Failure::Retry(Duration::from_secs(1))),
                Some(9) => {
                    if data != true {
                        self.resume = None;
                        self.seq = None;
                    }
                    return Err(Failure::Retry(Duration::from_secs(5)));
                }
                Some(11) => self.waiting_ack = false,
                _ => {}
            }
        }
        Ok(Poll {
            events,
            cursor: None,
        })
    }
}

fn identifiers(
    id: Option<&str>,
    user: Option<&str>,
    route: Option<&str>,
) -> Option<(String, String, String)> {
    let parse = |value: Option<&str>| {
        value
            .filter(|s| s.parse::<u64>().is_ok())
            .map(str::to_owned)
    };
    Some((parse(id)?, parse(user)?, parse(route)?))
}

impl Adapter for Discord {
    fn poll(&mut self, _: Option<&str>) -> Result<Poll, Failure> {
        let poll = self.listen();
        if poll.is_err() {
            self.ws = None;
            self.ready = false;
        }
        poll
    }

    fn ready(&self) -> bool {
        self.ready
    }

    fn send(&mut self, message: &Delivery) -> Result<(), Failure> {
        let channel = message
            .route
            .parse::<u64>()
            .map_err(|_| Failure::Rejected)?;
        let extra = write_command(message);
        let mut text: String = text_body(message)
            .chars()
            .scan(0, |count, ch| {
                *count += ch.len_utf16();
                (*count <= 1700).then_some(ch)
            })
            .collect();
        if !extra.is_empty() {
            text.push_str(&format!("\n{extra}"));
        }
        let mut body = json!({"content":text,"allowed_mentions":{"parse":[]},"flags":4,
            "nonce":message.key.chars().take(25).collect::<String>(), "enforce_nonce":true});
        let buttons: Vec<_> = message
            .buttons
            .iter()
            .filter(|b| !b.text_input)
            .map(|b| json!({"type":2,"style":2,"label":b.label,"custom_id":b.code}))
            .collect();
        if !buttons.is_empty() {
            body["components"] = json!(buttons
                .chunks(5)
                .map(|row| json!({"type":1,"components":row}))
                .collect::<Vec<_>>());
        }
        http(
            self.request(
                reqwest::Method::POST,
                &format!("/channels/{channel}/messages"),
            )
            .json(&body),
        )
        .map(|_| ())
    }
}

pub struct Slack {
    client: Client,
    base: String,
    token: String,
    app: String,
    ws: Option<Wire>,
    local: bool,
    acks: Vec<String>,
}

impl Slack {
    pub(super) fn new(token: &str, app: &str) -> Result<Self, Failure> {
        Self::open("https://slack.com/api", token, app, false)
    }
    /// Loopback wire fixture; no HTTP API path accepts Slack endpoints.
    pub fn with_mock(origin: &str, token: &str, app: &str) -> Result<Self, Failure> {
        let parsed = url::Url::parse(origin).map_err(|_| Failure::Rejected)?;
        if parsed.scheme() != "http" || parsed.host_str() != Some("127.0.0.1") {
            return Err(Failure::Rejected);
        }
        Self::open(origin, token, app, true)
    }
    fn open(base: &str, token: &str, app: &str, local: bool) -> Result<Self, Failure> {
        Ok(Self {
            client: client()?,
            base: base.trim_end_matches('/').into(),
            token: token.into(),
            app: app.into(),
            ws: None,
            local,
            acks: vec![],
        })
    }

    fn call(&self, command: &str, token: &str, data: &Value) -> Result<Value, Failure> {
        let mut request = self
            .client
            .post(format!("{}/{command}", self.base))
            .bearer_auth(token);
        if command != "apps.connections.open" {
            request = request.json(data);
        }
        let value = http(request)?;
        if value["ok"] == true {
            return Ok(value);
        }
        match value["error"].as_str() {
            Some("ratelimited") => Err(Failure::Retry(Duration::from_secs(5))),
            Some("internal_error") | None => Err(Failure::Unknown),
            _ => Err(Failure::Rejected),
        }
    }

    fn listen(&mut self) -> Result<Poll, Failure> {
        if self.ws.is_none() {
            let value = self.call("apps.connections.open", &self.app, &Value::Null)?;
            let url = value["url"].as_str().ok_or(Failure::Rejected)?;
            self.ws = Some(socket(url, self.local, |host| {
                host.ends_with(".slack.com")
            })?);
        }
        let ws = self.ws.as_mut().unwrap();
        let mut events = Vec::new();
        self.acks.clear();
        for _ in 0..40 {
            let Some(frame) = read(ws)? else { break };
            let Some(id) = frame["envelope_id"].as_str() else {
                if frame["type"] == "disconnect" {
                    return Err(Failure::Retry(Duration::from_secs(1)));
                }
                continue;
            };
            self.acks.push(id.to_string());
            let data = &frame["payload"];
            let event = &data["event"];
            let item = match frame["type"].as_str() {
                Some("events_api")
                    if event["type"] == "message"
                        && event["channel_type"] == "im"
                        && event["subtype"].is_null()
                        && event["bot_id"].is_null() =>
                {
                    event["text"].as_str().map(|text| {
                        (
                            data["event_id"].as_str().unwrap_or(id),
                            &event["user"],
                            &event["channel"],
                            Input::Text(text.into()),
                        )
                    })
                }
                Some("interactive") if data["type"] == "block_actions" => {
                    data["actions"][0]["value"].as_str().map(|code| {
                        (
                            id,
                            &data["user"]["id"],
                            &data["channel"]["id"],
                            Input::Button(code.into()),
                        )
                    })
                }
                _ => None,
            };
            if let Some((id, user, route, content)) = item {
                if let (Some(user), Some(route)) =
                    (user.as_str(), route.as_str().filter(|s| s.starts_with('D')))
                {
                    events.push(Inbound {
                        id: id.into(),
                        user: user.into(),
                        route: route.into(),
                        content,
                    });
                }
            }
        }
        Ok(Poll {
            events,
            cursor: None,
        })
    }
}

impl Adapter for Slack {
    fn poll(&mut self, _: Option<&str>) -> Result<Poll, Failure> {
        let result = self.listen();
        if result.is_err() {
            self.ws = None;
        }
        result
    }
    fn finish_poll(&mut self) -> Result<(), Failure> {
        if let Some(ws) = self.ws.as_mut() {
            for id in self.acks.drain(..) {
                if let Err(error) = write(ws, json!({"envelope_id":id})) {
                    self.ws = None;
                    return Err(error);
                }
            }
        }
        Ok(())
    }
    fn send(&mut self, m: &Delivery) -> Result<(), Failure> {
        if !m.route.starts_with('D') {
            return Err(Failure::Rejected);
        }
        let mut text = text_body(m);
        let extra = write_command(m);
        if !extra.is_empty() {
            text.push_str(&format!("\n{extra}"));
        }
        let mut body = json!({"channel":m.route,"text":text,"mrkdwn":false,"unfurl_links":false,"unfurl_media":false});
        let elements: Vec<_> = m.buttons.iter().filter(|b| !b.text_input)
            .map(|b| json!({"type":"button","text":{"type":"plain_text","text":b.label},"action_id":b.code,"value":b.code})).collect();
        if !elements.is_empty() {
            body["blocks"] = json!([
                {"type":"section","text":{"type":"plain_text","text":text}},
                {"type":"actions","elements":elements}
            ]);
        }
        self.call("chat.postMessage", &self.token, &body)
            .map(|_| ())
    }
}
