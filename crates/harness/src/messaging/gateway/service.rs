use super::{
    store::{Action, Audience, ConnectionConfig},
    *,
};
use crate::{
    controller::Controller,
    interactions::{Filter, Interaction, Kind, State},
    notifications::NotificationKind,
};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    thread,
    time::Instant,
};

const UNPAIRED: &str = "Pair this account in Control Center → Messaging.";
const FORBIDDEN: &str = "This account cannot perform that action.";

/// Reserves a peer for one chat turn. Dropping the guard releases the peer,
/// so a worker that panics cannot leave the peer marked busy forever.
struct ChatReservation {
    running: Arc<Mutex<HashSet<String>>>,
    peer: String,
}

impl ChatReservation {
    const LIMIT: usize = 8;

    fn acquire(running: &Arc<Mutex<HashSet<String>>>, peer: &str) -> Option<Self> {
        let mut active = running.lock().unwrap_or_else(|e| e.into_inner());
        if active.len() >= Self::LIMIT || !active.insert(peer.to_string()) {
            return None;
        }
        Some(Self {
            running: running.clone(),
            peer: peer.to_string(),
        })
    }
}

impl Drop for ChatReservation {
    fn drop(&mut self) {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.peer);
    }
}

impl Controller {
    pub(crate) fn connect_messaging(
        &self,
        platform: Platform,
        project: &str,
    ) -> Result<(), String> {
        self.board.project(project).map_err(|e| e.to_string())?;
        self.gateway.connect(&self.secrets, platform, project)
    }

    pub(crate) fn messaging_test(&self, platform: Platform, id: &str) -> Result<(), String> {
        let conn = self
            .gateway
            .connection(platform)?
            .ok_or("Connect the platform first.")?;
        let peer = self
            .gateway
            .peers(platform, &conn.generation)?
            .into_iter()
            .find(|p| p.id == id && p.settings.allowed)
            .ok_or("Select an allowed paired user.")?;
        self.message(
            &conn,
            Some(&peer),
            &peer.route,
            &format!("test-{}", opaque()),
            "Entropy test message.",
            &[],
            Audience::General,
        )
    }

    fn message(
        &self,
        conn: &ConnectionConfig,
        peer: Option<&Peer>,
        route: &str,
        key: &str,
        text: &str,
        choices: &[(String, Action)],
        audience: Audience,
    ) -> Result<(), String> {
        let Some(effect) = self.gateway.key(&conn.generation, peer, route, key)? else {
            return Ok(());
        };
        let text: String = redact(&self.secrets, text).chars().take(1400).collect();
        let choices: Vec<_> = choices
            .iter()
            .map(|(label, action)| (redact(&self.secrets, label), action.clone()))
            .collect();
        self.gateway.enqueue(
            &effect,
            &conn.generation,
            peer,
            route,
            &text,
            &choices,
            audience,
        )?;
        Ok(())
    }

    /// Exercise a production gateway cycle with a substitute transport.
    /// Sample the delivery clock after collection and polling can enqueue rows.
    pub fn messaging_step(
        self: &Arc<Self>,
        platform: Platform,
        adapter: &mut dyn Adapter,
        now: impl FnOnce() -> DateTime<Utc>,
    ) -> Result<usize, String> {
        let conn = self
            .gateway
            .connection(platform)?
            .ok_or("Connect the platform first.")?;
        self.messaging_collect(platform, &conn)?;
        self.messaging_poll(platform, &conn, adapter, |p, e, profile| {
            let _ = self.messaging_chat(platform, p, e, profile);
        })
        .map_err(|e| e.to_string())?;
        self.gateway
            .deliver(&conn.generation, adapter, now().timestamp())
    }

    pub(crate) fn start_messaging(self: &Arc<Self>) {
        for platform in Platform::ALL {
            let c = Arc::downgrade(self);
            thread::spawn(move || {
                let running = Arc::new(Mutex::new(HashSet::new()));
                let mut current: Option<(String, Vec<String>, Box<dyn Adapter>)> = None;
                let mut collect_at = Instant::now();
                let mut poll_at = Instant::now();
                let mut failures: u32 = 0;
                loop {
                    thread::sleep(Duration::from_secs(1));
                    let Some(c) = c.upgrade() else { break };
                    let Ok(Some(conn)) = c.gateway.connection(platform) else {
                        current = None;
                        continue;
                    };
                    let Ok(values) = credentials(&c.secrets, platform) else {
                        let _ = c.gateway.status(&conn.generation, "credentials_missing");
                        current = None;
                        continue;
                    };
                    // Do not send new credentials to an old destination after host-side changes.
                    if Connect::for_host(&conn.config.project_id, platform, &values)
                        .ok()
                        .as_ref()
                        != Some(&conn.config)
                    {
                        let _ = c.gateway.status(&conn.generation, "reconnect_required");
                        current = None;
                        continue;
                    }
                    if current.as_ref().is_none_or(|(generation, old, _)| {
                        generation != &conn.generation || old != &values
                    }) {
                        // A disconnect and credential update may have happened
                        // between reading the connection and the credential store.
                        if !matches!(
                            c.gateway.connection(platform),
                            Ok(Some(latest)) if latest.generation == conn.generation
                        ) {
                            current = None;
                            continue;
                        }
                        let Ok(adapter) =
                            adapters::open(platform, &conn.config, &values, conn.since)
                        else {
                            let _ = c.gateway.status(&conn.generation, "unavailable");
                            continue;
                        };
                        current = Some((conn.generation.clone(), values, adapter));
                        collect_at = Instant::now();
                        poll_at = Instant::now();
                        failures = 0;
                    }
                    let (_, _, adapter) = current.as_mut().unwrap();
                    if Instant::now() >= collect_at {
                        let _ = c.messaging_collect(platform, &conn);
                        collect_at = Instant::now() + Duration::from_secs(5);
                    }
                    let _ = c.gateway.deliver(
                        &conn.generation,
                        adapter.as_mut(),
                        Utc::now().timestamp(),
                    );
                    if Instant::now() < poll_at {
                        continue;
                    }
                    match c.messaging_poll(
                        platform,
                        &conn,
                        adapter.as_mut(),
                        |peer, event, profile| {
                            let Some(reservation) = ChatReservation::acquire(&running, &peer.id)
                            else {
                                let _ = c.message(
                                    &conn,
                                    Some(&peer),
                                    &peer.route,
                                    &format!("busy-{}", event.id),
                                    "A chat turn is running. Try again later.",
                                    &[],
                                    Audience::Operator,
                                );
                                return;
                            };
                            let c = c.clone();
                            thread::spawn(move || {
                                // The guard releases the peer even if the chat panics.
                                let _reservation = reservation;
                                let _ = c.messaging_chat(platform, peer.clone(), event, profile);
                            });
                        },
                    ) {
                        Ok(()) => failures = 0,
                        Err(failure) => {
                            failures += 1;
                            let seconds = match failure {
                                Failure::Retry(delay) => delay.as_secs(),
                                _ => 0,
                            };
                            poll_at = Instant::now()
                                + Duration::from_secs(seconds.max(1 << failures.min(8)).min(86400));
                        }
                    }
                }
            });
        }
    }

    fn messaging_poll(
        &self,
        platform: Platform,
        conn: &ConnectionConfig,
        adapter: &mut dyn Adapter,
        mut chat: impl FnMut(Peer, Inbound, Option<String>),
    ) -> Result<(), Failure> {
        let batch = match adapter.poll(conn.cursor.as_deref()) {
            Ok(batch) => batch,
            Err(failure) => {
                let _ = self.gateway.status(&conn.generation, "unavailable");
                return Err(failure);
            }
        };
        self.gateway
            .status(
                &conn.generation,
                if adapter.ready() {
                    "connected"
                } else {
                    "connecting"
                },
            )
            .map_err(|_| Failure::Unknown)?;
        for event in batch.events {
            if event.id.len() > 512 || event.user.len() > 512 || event.route.len() > 512 {
                continue;
            }
            if self
                .gateway
                .first_event(&conn.generation, &event.id)
                .map_err(|_| Failure::Unknown)?
            {
                self.messaging_inbound(platform, conn, event, &mut chat)
                    .map_err(|_| Failure::Unknown)?;
            }
        }
        if let Some(cursor) = batch.cursor {
            self.gateway
                .cursor(&conn.generation, &cursor)
                .map_err(|_| Failure::Unknown)?;
        }
        adapter.finish_poll()
    }

    fn messaging_inbound(
        &self,
        platform: Platform,
        conn: &ConnectionConfig,
        mut event: Inbound,
        chat: &mut impl FnMut(Peer, Inbound, Option<String>),
    ) -> Result<(), String> {
        let peer = self
            .gateway
            .peers(platform, &conn.generation)?
            .into_iter()
            .find(|p| p.user == event.user && p.route == event.route);
        let key = format!("in-{}", event.id);
        let reply =
            |text| self.message(conn, None, &event.route, &key, text, &[], Audience::General);
        if let Input::Text(text) = &event.content {
            if let Some(pair) = platform_command(text, "pair ") {
                let parts: Vec<_> = pair.split_whitespace().take(3).collect();
                let valid = match (platform, parts.as_slice()) {
                    (Platform::Email, [code, proof]) => {
                        self.gateway
                            .pair(conn, &event.user, &event.route, code, Some(proof))?
                    }
                    (Platform::Email, _) => false,
                    (_, [code]) => {
                        self.gateway
                            .pair(conn, &event.user, &event.route, code, None)?
                    }
                    _ => false,
                };
                if platform == Platform::Email && !valid {
                    return Ok(());
                }
                return reply(if valid {
                    "Paired. Ask the operator to allow this account."
                } else {
                    UNPAIRED
                });
            }
        }
        let Some(peer) = peer else {
            // Do not send automatic replies to an unauthenticated SMTP From.
            return if platform == Platform::Email {
                Ok(())
            } else {
                reply(UNPAIRED)
            };
        };
        if platform == Platform::Email {
            // SMTP From alone is not authentication. Prove possession of the
            // private key issued with the pairing code on every inbound email.
            let Input::Text(text) = &mut event.content else {
                return Ok(());
            };
            let Some((proof, body)) = text.trim_start().split_once('\n') else {
                return Ok(());
            };
            if peer.email_hash.as_ref() != proof.trim().strip_prefix("/key ").map(hash).as_ref() {
                return Ok(());
            }
            *text = body.trim_start().into();
        }
        if !peer.settings.allowed {
            return reply(FORBIDDEN);
        }
        if peer.settings.role != Role::Operator {
            return reply(FORBIDDEN);
        }
        let answer = match &event.content {
            Input::Button(code) => Some((code.as_str(), None)),
            Input::Text(text) => platform_command(text, "answer ").map(|body| {
                body.split_once(char::is_whitespace)
                    .map_or((body, None), |(code, text)| (code, Some(text.trim())))
            }),
        };
        if let Some((code, text)) = answer {
            let result =
                match self
                    .gateway
                    .action(&peer, code, text.is_some_and(|text| !text.is_empty()))?
                {
                    Some(Action::Profile { id, text }) => {
                        chat(
                            peer,
                            Inbound {
                                content: Input::Text(text),
                                ..event
                            },
                            Some(id),
                        );
                        return Ok(());
                    }
                    Some(action) if peer.settings.preferences.requests => {
                        self.messaging_answer(action, text)
                    }
                    _ => Err("Action unavailable.".into()),
                };
            return self.message(
                conn,
                Some(&peer),
                &event.route,
                &key,
                if result.is_ok() {
                    "Answer recorded."
                } else {
                    "This answer could not be accepted. It may already be resolved."
                },
                &[],
                Audience::Operator,
            );
        }
        let Input::Text(text) = &mut event.content else {
            return Ok(());
        };
        if text.trim().is_empty() {
            return Ok(());
        }
        *text = redact(&self.secrets, text).chars().take(12_000).collect();
        if let Some(profile) = self.mentioned_profile(&conn.config.project_id, text)? {
            let current = peer
                .session
                .as_ref()
                .and_then(|id| self.sessions.get(id).ok().flatten());
            if current.is_none_or(|session| session.profile_id != profile.id) {
                return self.message(
                    conn,
                    Some(&peer),
                    &event.route,
                    &key,
                    &format!("Switch to {} and send this message?", profile.config.name),
                    &[(
                        "Switch profile".into(),
                        Action::Profile {
                            id: profile.id,
                            text: text.clone(),
                        },
                    )],
                    Audience::Operator,
                );
            }
        }
        chat(peer, event, None);
        Ok(())
    }

    fn messaging_chat(
        &self,
        platform: Platform,
        peer: Peer,
        event: Inbound,
        profile: Option<String>,
    ) -> Result<(), String> {
        let Some(conn) = self
            .gateway
            .connection(platform)?
            .filter(|c| c.generation == peer.generation)
        else {
            return Ok(());
        };
        let Some(peer) = self
            .gateway
            .peers(platform, &conn.generation)?
            .into_iter()
            .find(|p| p.id == peer.id && p.settings.allowed && p.settings.role == Role::Operator)
        else {
            return Ok(());
        };
        let project = &conn.config.project_id;
        let session = if let Some(id) = &peer.session {
            if let Some(profile) = &profile {
                self.switch_chat_profile(id, profile)?;
            }
            id.clone()
        } else {
            let profile = self.active_profile(
                project,
                profile.as_deref().unwrap_or(crate::profiles::GENERAL),
            )?;
            let agent = self.profile_agent(&profile)?;
            // Stable mapped identity in the chat record, not a user-supplied display name.
            let title = format!("{} chat ({})", platform.key(), peer.id);
            let s = self
                .sessions
                .create_profile(&agent.name, project, &title, &profile.id)
                .map_err(|e| e.to_string())?;
            self.gateway.save_session(&peer.id, &s.id)?;
            s.id
        };
        let Input::Text(text) = event.content else {
            return Ok(());
        };
        let response = self.chat_platform_data(project, &session, &quote(&text));
        let text = match &response {
            Ok(response) if response.error.is_none() && !response.text.trim().is_empty() => {
                response.text.as_str()
            }
            _ => "The chat turn did not complete. Check the session in Entropy.",
        };
        self.message(
            &conn,
            Some(&peer),
            &peer.route,
            &format!("chat-{}", event.id),
            text,
            &[],
            Audience::Operator,
        )
    }

    fn messaging_answer(&self, action: Action, text: Option<&str>) -> Result<(), String> {
        let item = match action {
            Action::Approval { id, approve } => {
                if text.is_some() {
                    return Err("Choose Approve or Deny.".into());
                }
                self.permissions.resolve_external(
                    &id,
                    approve,
                    crate::tool_permissions::Remember::Once,
                    None,
                    None,
                )?;
                return Ok(());
            }
            Action::Profile { .. } => return Err("Profile switch requires a chat session.".into()),
            Action::Decline(id) => self.interactions.decline(&id)?,
            Action::Answer { id, index } if text.is_none() => {
                let item = self.interactions.get(&id)?.ok_or("Question not found.")?;
                let label = item.payload["questions"][0]["options"][index]["label"]
                    .as_str()
                    .ok_or("Choice no longer available.")?;
                self.interactions
                    .answer(&id, json!({"answers":[[label]]}), None)?
            }
            Action::Answer { .. } => return Err("Use the choice without additional text.".into()),
            Action::Reply(id) => {
                let item = self.interactions.get(&id)?.ok_or("Question not found.")?;
                let text = text
                    .filter(|text| !text.is_empty())
                    .ok_or("Answer is required.")?;
                let values = if item.payload["questions"]
                    .as_array()
                    .is_some_and(|q| q.len() == 1)
                {
                    json!([quote(&redact(&self.secrets, text))])
                } else {
                    let mut values: Vec<Value> = serde_json::from_str(text)
                        .map_err(|_| "Use a JSON list with one answer per question.")?;
                    for value in &mut values {
                        if let Some(text) = value.as_str() {
                            *value = json!(quote(&redact(&self.secrets, text)));
                        }
                    }
                    json!(values)
                };
                self.interactions
                    .answer(&id, json!({"answers":values}), None)?
            }
        };
        self.resume_interaction(&item)
    }

    fn messaging_collect(&self, platform: Platform, conn: &ConnectionConfig) -> Result<(), String> {
        let peers: Vec<_> = self
            .gateway
            .peers(platform, &conn.generation)?
            .into_iter()
            .filter(|p| p.settings.allowed)
            .collect();
        let Some(oldest) = peers.iter().map(|p| p.since).min() else {
            return Ok(());
        };
        let project = conn.config.project_id.as_str();
        if peers.iter().any(|p| p.settings.preferences.cards) {
            let events = {
                let db = self.board.conn_for_events().map_err(|e| e.to_string())?;
                let mut stmt = db.prepare(
                    "SELECT e.seq,e.at,c.payload,e.kind FROM events e JOIN cards c ON e.card_id=c.id
                     WHERE c.project_id=?1 AND julianday(e.at)>=julianday(?2)
                       AND (e.kind IN ('card.done','card.review','review.reopened')
                         OR (e.kind='card.moved' AND e.detail='review'))"
                ).map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(
                        rusqlite::params![project, to_time(oldest).to_rfc3339()],
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, String>(3)?,
                            ))
                        },
                    )
                    .map_err(|e| e.to_string())?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?
            };
            for (seq, at, card, kind) in events {
                let Ok(card) = serde_json::from_str::<crate::board::Card>(&card) else {
                    continue;
                };
                let Ok(at) = at.parse::<DateTime<Utc>>() else {
                    continue;
                };
                let title = if kind == "card.done" {
                    "Card done"
                } else {
                    "Review needed"
                };
                for peer in peers
                    .iter()
                    .filter(|p| p.settings.preferences.cards && to_time(p.since) <= at)
                {
                    self.message(
                        conn,
                        Some(peer),
                        &peer.route,
                        &format!("card-{seq}"),
                        &format!("{title}: {} ({})", card.title, card.id),
                        &[],
                        Audience::Cards,
                    )?;
                }
            }
        }
        if peers.iter().any(|p| {
            p.settings.preferences.forge
                || p.settings.preferences.spending
                || p.settings.preferences.hosts
                || p.settings.preferences.chat
        }) {
            for notice in self.notifications.since(to_time(oldest))? {
                let valid_scope = if let Some(id) = &notice.card_id {
                    self.board
                        .card(id)
                        .ok()
                        .is_some_and(|c| c.project_id == project)
                } else if let Some(id) = &notice.session_id {
                    self.sessions
                        .get(id)
                        .ok()
                        .flatten()
                        .is_some_and(|s| s.project == project)
                } else {
                    true
                };
                if !valid_scope {
                    continue;
                }
                for peer in peers.iter().filter(|p| to_time(p.since) <= notice.at) {
                    let prefs = &peer.settings.preferences;
                    let audience = match notice.kind {
                        NotificationKind::Info
                            if notice.id.starts_with("forge-") && prefs.forge =>
                        {
                            Audience::Forge
                        }
                        NotificationKind::Warning
                            if notice.title == "Spending limit warning" && prefs.spending =>
                        {
                            Audience::Spending
                        }
                        NotificationKind::Blocked
                            if notice.title == "Spending limit paused this card"
                                && prefs.spending =>
                        {
                            Audience::Spending
                        }
                        NotificationKind::Warning | NotificationKind::Failed
                            if notice.title.starts_with("Host ") && prefs.hosts =>
                        {
                            Audience::Hosts
                        }
                        NotificationKind::Info
                        | NotificationKind::Warning
                        | NotificationKind::Error
                            if prefs.chat
                                && peer.settings.role == Role::Operator
                                && peer.session.is_some()
                                && notice.session_id == peer.session =>
                        {
                            Audience::Chat
                        }
                        _ => continue,
                    };
                    let detail = if notice.card_id.is_some() || notice.session_id.is_some() {
                        format!("{}\n{}", notice.title, quote(&notice.body))
                    } else {
                        notice.title.clone()
                    };
                    self.message(
                        conn,
                        Some(peer),
                        &peer.route,
                        &notice.id,
                        &detail,
                        &[],
                        audience,
                    )?;
                }
            }
        }
        let operators: Vec<_> = peers
            .iter()
            .filter(|p| p.settings.role == Role::Operator && p.settings.preferences.requests)
            .collect();
        if operators.is_empty() {
            return Ok(());
        }
        for item in self.interactions.list(Filter {
            project: Some(project),
            state: Some(State::Pending),
            ..Filter::default()
        })? {
            if item.kind != Kind::Question {
                continue;
            }
            let (prompt, choices) = question(&item);
            for peer in operators
                .iter()
                .copied()
                .filter(|p| to_time(p.since) <= item.created_at)
            {
                self.message(
                    conn,
                    Some(peer),
                    &peer.route,
                    &item.id,
                    &prompt,
                    &choices,
                    Audience::Requests,
                )?;
            }
        }
        for approval in self.permissions.pending(None)? {
            if approval.project.as_deref() != Some(project)
                || crate::tool_permissions::requires_signed_in_operator(&approval.tool)
            {
                continue;
            }
            let resources = serde_json::to_string(&approval.resources).unwrap_or_default();
            let text = format!(
                "Approve this tool call once? {}\nCheck the call in Entropy before approving.\n{}",
                approval.tool,
                quote(&resources)
            );
            let choices = [
                (
                    String::from("Approve once"),
                    Action::Approval {
                        id: approval.id.clone(),
                        approve: true,
                    },
                ),
                (
                    String::from("Deny"),
                    Action::Approval {
                        id: approval.id.clone(),
                        approve: false,
                    },
                ),
            ];
            for peer in operators
                .iter()
                .copied()
                .filter(|p| to_time(p.since) <= approval.created_at)
            {
                self.message(
                    conn,
                    Some(peer),
                    &peer.route,
                    &approval.id,
                    &text,
                    &choices,
                    Audience::Requests,
                )?;
            }
        }
        Ok(())
    }
}

fn to_time(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_default()
}

fn platform_command<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let text = text.trim();
    text.strip_prefix('/').unwrap_or(text).strip_prefix(prefix)
}

fn question(item: &Interaction) -> (String, Vec<(String, Action)>) {
    let mut prompt = String::from("Question from Entropy:");
    let mut choices = Vec::new();
    if let Some(questions) = item.payload["questions"].as_array() {
        for q in questions {
            if let Some(text) = q["question"].as_str() {
                prompt.push_str(&format!("\n{}", quote(text)));
            }
        }
        if let [q] = questions.as_slice() {
            if let Some(options) = q["options"].as_array() {
                for (index, option) in options.iter().enumerate().take(18) {
                    if let Some(label) = option["label"].as_str() {
                        choices.push((
                            label.into(),
                            Action::Answer {
                                id: item.id.clone(),
                                index,
                            },
                        ));
                    }
                }
            }
        } else {
            prompt.push_str("\nFor a text answer, use a JSON list with one answer per question.");
        }
        prompt.push_str(
            "\nFor a text answer, use the Write answer command with your answer after the code.",
        );
    }
    choices.push(("Write answer".into(), Action::Reply(item.id.clone())));
    choices.push(("Decline".into(), Action::Decline(item.id.clone())));
    (prompt, choices)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panicking_chat_worker_releases_the_peer_reservation() {
        let running = Arc::new(Mutex::new(HashSet::new()));
        let worker = {
            let reservation = ChatReservation::acquire(&running, "peer-1").expect("free peer");
            thread::spawn(move || {
                let _reservation = reservation;
                panic!("chat worker crashed");
            })
        };
        assert!(worker.join().is_err(), "the worker must panic");
        assert!(
            running.lock().unwrap().is_empty(),
            "a panic left the peer reserved forever"
        );
    }

    #[test]
    fn a_reservation_admits_eight_peers_once_each() {
        let running = Arc::new(Mutex::new(HashSet::new()));
        let guards: Vec<_> = (0..8)
            .map(|i| ChatReservation::acquire(&running, &format!("peer-{i}")))
            .collect::<Option<_>>()
            .expect("eight free peers");
        assert!(ChatReservation::acquire(&running, "peer-8").is_none());
        assert!(ChatReservation::acquire(&running, "peer-0").is_none());
        drop(guards);
        assert!(ChatReservation::acquire(&running, "peer-8").is_some());
    }
}
