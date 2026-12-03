use super::*;

fn path_id(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

pub struct Matrix {
    client: Client,
    base: String,
    token: String,
    me: Option<String>,
    since: i64,
}

impl Matrix {
    pub fn new(origin: &str, token: &str, since: i64) -> Result<Self, Failure> {
        Ok(Self {
            client: client()?,
            base: format!("{}/_matrix/client/v3", origin.trim_end_matches('/')),
            token: token.into(),
            me: None,
            since,
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    fn identity(&mut self) -> Result<&str, Failure> {
        if self.me.is_none() {
            let identity = http(self.request(reqwest::Method::GET, "/account/whoami"))?;
            self.me = Some(
                identity["user_id"]
                    .as_str()
                    .ok_or(Failure::Rejected)?
                    .into(),
            );
        }
        self.me.as_deref().ok_or(Failure::Rejected)
    }

    fn private_room(&self, me: &str, room: &str, peer: &str) -> Result<bool, Failure> {
        if !room.starts_with('!') || !peer.starts_with('@') || me == peer {
            return Ok(false);
        }
        let room = path_id(room);
        let members = http(self.request(
            reqwest::Method::GET,
            &format!("/rooms/{room}/joined_members"),
        ))?;
        let Some(joined) = members["joined"].as_object() else {
            return Ok(false);
        };
        if joined.len() != 2 || !joined.contains_key(me) || !joined.contains_key(peer) {
            return Ok(false);
        }
        let res = self
            .request(
                reqwest::Method::GET,
                &format!("/rooms/{room}/state/m.room.encryption"),
            )
            .send()
            .map_err(|_| Failure::Retry(Duration::from_secs(2)))?;
        // Two currently joined members is not enough: new members of a public
        // room or a room with shared history could read an earlier approval.
        if res.status() != reqwest::StatusCode::NOT_FOUND {
            return Ok(false);
        }
        let get = |state| {
            http(self.request(
                reqwest::Method::GET,
                &format!("/rooms/{room}/state/{state}"),
            ))
        };
        let rules = get("m.room.join_rules")?;
        if rules["join_rule"] != "invite" {
            return Ok(false);
        }
        let history = get("m.room.history_visibility")?;
        Ok(history["history_visibility"] == "joined")
    }
}

impl Adapter for Matrix {
    fn poll(&mut self, cursor: Option<&str>) -> Result<Poll, Failure> {
        let me = self.identity()?.to_string();
        let filter = json!({"presence":{"types":[]},"account_data":{"types":[]},"room":{
            "state":{"types":[]},"account_data":{"types":[]},"ephemeral":{"types":[]},
            "timeline":{"types":["m.room.message"],"limit":30}}})
        .to_string();
        let mut req = self
            .request(reqwest::Method::GET, "/sync")
            .query(&[("filter", filter.as_str()), ("timeout", "1000")]);
        if let Some(cursor) = cursor {
            req = req.query(&[("since", cursor)]);
        }
        let sync = http(req)?;
        let cursor = sync["next_batch"]
            .as_str()
            .ok_or(Failure::Rejected)?
            .to_string();
        if let Some(invited) = sync["rooms"]["invite"].as_object() {
            for (room, info) in invited.iter().take(20) {
                let invite = info["invite_state"]["events"]
                    .as_array()
                    .and_then(|events| {
                        events.iter().find(|event| {
                            event["type"] == "m.room.member" && event["state_key"] == me
                        })
                    });
                if invite.is_some_and(|event| event["content"]["is_direct"] == true) {
                    let _ = http(
                        self.request(reqwest::Method::POST, &format!("/join/{}", path_id(room)))
                            .json(&json!({})),
                    );
                }
            }
        }
        let mut events = Vec::new();
        if let Some(joined) = sync["rooms"]["join"].as_object() {
            for (room, data) in joined {
                let Some(timeline) = data["timeline"]["events"].as_array() else {
                    continue;
                };
                let mut sender = None;
                for e in timeline {
                    let (Some(user), Some(id), Some(text)) = (
                        e["sender"].as_str(),
                        e["event_id"].as_str(),
                        e["content"]["body"].as_str(),
                    ) else {
                        continue;
                    };
                    if user == me
                        || e["type"] != "m.room.message"
                        || e["content"]["msgtype"] != "m.text"
                        || !e["content"]["m.relates_to"].is_null()
                        || e["origin_server_ts"].as_i64().unwrap_or_default()
                            < self.since.saturating_mul(1000)
                    {
                        continue;
                    }
                    if sender.is_none() {
                        if !self.private_room(&me, room, user)? {
                            break;
                        }
                        sender = Some(user);
                    }
                    if sender != Some(user) {
                        continue;
                    }
                    events.push(Inbound {
                        id: id.into(),
                        user: user.into(),
                        route: format!("{room}\n{user}"),
                        content: Input::Text(text.into()),
                    });
                }
            }
        }
        Ok(Poll {
            events,
            cursor: Some(cursor),
        })
    }

    fn send(&mut self, m: &Delivery) -> Result<(), Failure> {
        let (room, who) = m.route.split_once('\n').ok_or(Failure::Rejected)?;
        let me = self.identity()?.to_string();
        if !self.private_room(&me, room, who)? {
            return Err(Failure::Rejected);
        }
        let path = format!(
            "/rooms/{}/send/m.room.message/{}",
            path_id(room),
            path_id(&m.key)
        );
        http(
            self.request(reqwest::Method::PUT, &path)
                .json(&json!({"msgtype":"m.text","body":m.fallback()})),
        )
        .map(|_| ())
    }
}
