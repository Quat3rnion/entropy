//! Wake dispatch: durable outbox wakes become bounded coordination-only
//! turns in the background, live runs receive messages through the session
//! injection seam, notes go through the authorized comment path, and
//! cancellation stops dispatch. Loopback fixtures only; no live calls.

use harness::agents::{AgentDefinition, AgentScope};
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::sessions::{InjectionKind, InjectionState, SessionStatus};
use harness::tool_permissions::{
    OrderedRule, PermissionResource, PermissionSet, RuleOrder, ToolPermission, ToolRule,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

struct Fixture {
    api: Api,
    project: String,
    dir: std::path::PathBuf,
}

impl Fixture {
    fn named(name: &str) -> Self {
        let dir = Controller::scratch(name);
        let c = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
        let project = c.board.create_project("demo").unwrap().id;
        for agent in ["scout", "peer"] {
            c.agents
                .upsert(&AgentDefinition {
                    name: agent.into(),
                    soul_md: String::new(),
                    system_prompt: "Coordinate.".into(),
                    model: String::new(),
                    planner_model: None,
                    editor_model: None,
                    tool_allow: vec![],
                    scope: AgentScope::Project(project.clone()),
                })
                .unwrap();
        }
        Self {
            api: Api::new(c),
            project,
            dir,
        }
    }

    fn controller(&self) -> &Arc<Controller> {
        &self.api.controller
    }

    fn db(&self) -> Connection {
        let conn = Connection::open(self.dir.join("messaging.db")).unwrap();
        conn.busy_timeout(Duration::from_secs(5)).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS message_outbox (
                 message_id INTEGER NOT NULL,
                 project TEXT NOT NULL,
                 recipient TEXT NOT NULL,
                 sender_kind TEXT NOT NULL CHECK (sender_kind IN ('operator','agent')),
                 causal_depth INTEGER NOT NULL DEFAULT 0,
                 wake INTEGER NOT NULL DEFAULT 0 CHECK (wake IN (0,1)),
                 created_at TEXT NOT NULL,
                 dispatched_at TEXT,
                 PRIMARY KEY (message_id, project, recipient));
             CREATE TABLE IF NOT EXISTS wake_cancel (
                 project TEXT NOT NULL, worker TEXT NOT NULL,
                 message_id INTEGER NOT NULL,
                 PRIMARY KEY (project, worker, message_id));",
        )
        .unwrap();
        conn
    }

    /// A loopback provider that answers with the queued replies.
    fn provider(&self, replies: Vec<Value>) -> Arc<Mutex<Vec<Value>>> {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        self.controller()
            .providers
            .create_with_protocol(
                "Mock",
                ProviderKind::Local,
                "test-model",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap();
        let seen = Arc::new(Mutex::new(vec![]));
        let captured = seen.clone();
        std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            while let Ok(Some(mut request)) = server.recv_timeout(TEST_WAIT) {
                captured
                    .lock()
                    .unwrap()
                    .push(serde_json::from_reader(request.as_reader()).unwrap());
                let reply = replies
                    .next()
                    .unwrap_or_else(|| answer("Unexpected request"));
                let _ = request.respond(tiny_http::Response::from_string(reply.to_string()));
            }
        });
        seen
    }

    /// A loopback provider that holds every request until released, so a
    /// test can prove the sweep returned before inference finished.
    fn blocking_provider(&self) -> (Arc<Mutex<Vec<Value>>>, Arc<Mutex<bool>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        self.controller()
            .providers
            .create_with_protocol(
                "Mock",
                ProviderKind::Local,
                "test-model",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap();
        let seen = Arc::new(Mutex::new(vec![]));
        let captured = seen.clone();
        let released = Arc::new(Mutex::new(false));
        let hold = released.clone();
        std::thread::spawn(move || {
            while let Ok(Some(mut request)) = server.recv_timeout(TEST_WAIT) {
                captured
                    .lock()
                    .unwrap()
                    .push(serde_json::from_reader(request.as_reader()).unwrap());
                while !*hold.lock().unwrap() {
                    std::thread::sleep(Duration::from_millis(10));
                }
                let _ = request.respond(tiny_http::Response::from_string(
                    answer("Delayed.").to_string(),
                ));
            }
        });
        (seen, released)
    }

    fn post(&self, path: &str, body: Value) -> Value {
        let (status, text) = self.api.handle("POST", path, &body.to_string());
        assert!(
            status == 200 || status == 201,
            "POST {path}: {status} {text}"
        );
        serde_json::from_str(&text).unwrap()
    }

    /// A durable DM seeded directly into the store, optionally card-scoped.
    /// Wake rows are added separately with `outbox`; an inbox row alone is a
    /// legacy hint and must never dispatch.
    fn seeded_dm(&self, sender: &str, recipient: &str, body: &str, card: Option<&str>) -> i64 {
        self.seeded_dm_scoped(sender, recipient, body, card, None)
    }

    /// A durable DM seeded with an explicit scope session, the way the agent
    /// messaging tools record the sender's run context.
    fn seeded_dm_scoped(
        &self,
        sender: &str,
        recipient: &str,
        body: &str,
        card: Option<&str>,
        session: Option<&str>,
    ) -> i64 {
        let conn = self.db();
        let payload = json!({"id": 0, "sender": sender, "kind": "Direct",
                             "body": body, "mentions": []})
        .to_string();
        let id: i64 = conn
            .query_row(
                "SELECT max(coalesce((SELECT max(id) FROM m4_messages), 0),
                             coalesce((SELECT max(id) FROM message_scope), 0)) + 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO m4_messages(id, payload) VALUES (?1, ?2)",
            params![id, payload],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_scope VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
            params![
                id,
                self.project,
                card,
                session,
                chrono::Utc::now().to_rfc3339()
            ],
        )
        .unwrap();
        for name in [sender, recipient] {
            conn.execute(
                "INSERT OR IGNORE INTO m4_workers(project, name) VALUES (?1, ?2)",
                params![self.project, name],
            )
            .unwrap();
        }
        id
    }

    /// One durable outbox row: the trusted enqueue record.
    fn outbox(&self, message_id: i64, recipient: &str, sender_kind: &str, depth: i64, wake: bool) {
        let conn = self.db();
        conn.execute(
            "INSERT OR IGNORE INTO message_outbox
                 (message_id, project, recipient, sender_kind, causal_depth, wake, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                message_id,
                self.project,
                recipient,
                sender_kind,
                depth,
                i64::from(wake),
                chrono::Utc::now().to_rfc3339()
            ],
        )
        .unwrap();
    }

    /// A durable reply seeded directly into the store, with the scope and
    /// inbox rows the enqueue path would have written for the recipient.
    #[allow(clippy::too_many_arguments)]
    fn seeded_reply(
        &self,
        sender: &str,
        recipient: &str,
        body: &str,
        question: i64,
        card: Option<&str>,
        channel: Option<&str>,
        mentions: &[&str],
    ) -> i64 {
        let conn = self.db();
        let payload = json!({"id": 0, "sender": sender,
                             "kind": {"Reply": {"question": question}},
                             "body": body, "mentions": mentions})
        .to_string();
        let id: i64 = conn
            .query_row(
                "SELECT max(coalesce((SELECT max(id) FROM m4_messages), 0),
                             coalesce((SELECT max(id) FROM message_scope), 0)) + 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO m4_messages(id, payload) VALUES (?1, ?2)",
            params![id, payload],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_scope VALUES (?1, ?2, ?3, NULL, ?4, ?5)",
            params![
                id,
                self.project,
                card,
                channel,
                chrono::Utc::now().to_rfc3339()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO m4_inbox(project, worker, id, wake_at) VALUES (?1, ?2, ?3, ?4)",
            params![self.project, recipient, id, chrono::Utc::now().timestamp()],
        )
        .unwrap();
        for name in [sender, recipient] {
            conn.execute(
                "INSERT OR IGNORE INTO m4_workers(project, name) VALUES (?1, ?2)",
                params![self.project, name],
            )
            .unwrap();
        }
        id
    }

    /// A durable channel post seeded directly into the store, with inbox
    /// rows for the members it enqueues to.
    fn seeded_channel_post(
        &self,
        sender: &str,
        channel: &str,
        body: &str,
        mentions: &[&str],
        inboxes: &[&str],
    ) -> i64 {
        let conn = self.db();
        let payload = json!({"id": 0, "sender": sender,
                             "kind": {"Post": {"channel": {"named": channel}}},
                             "body": body, "mentions": mentions})
        .to_string();
        let id: i64 = conn
            .query_row(
                "SELECT max(coalesce((SELECT max(id) FROM m4_messages), 0),
                             coalesce((SELECT max(id) FROM message_scope), 0)) + 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO m4_messages(id, payload) VALUES (?1, ?2)",
            params![id, payload],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_scope VALUES (?1, ?2, NULL, NULL, ?3, ?4)",
            params![id, self.project, channel, chrono::Utc::now().to_rfc3339()],
        )
        .unwrap();
        for name in inboxes {
            conn.execute(
                "INSERT INTO m4_inbox(project, worker, id, wake_at) VALUES (?1, ?2, ?3, ?4)",
                params![self.project, name, id, chrono::Utc::now().timestamp()],
            )
            .unwrap();
        }
        for name in std::iter::once(sender).chain(inboxes.iter().copied()) {
            conn.execute(
                "INSERT OR IGNORE INTO m4_workers(project, name) VALUES (?1, ?2)",
                params![self.project, name],
            )
            .unwrap();
        }
        id
    }

    fn dispatched(&self, message_id: i64, recipient: &str) -> bool {
        let conn = self.db();
        conn.query_row(
            "SELECT dispatched_at IS NOT NULL FROM message_outbox
             WHERE project = ?1 AND recipient = ?2 AND message_id = ?3",
            params![self.project, recipient, message_id],
            |row| row.get::<_, bool>(0),
        )
        .unwrap()
    }

    /// Simulate a wake already dispatched inside the rolling hour: the peer
    /// cap counts actual dispatches, never merely created rows.
    fn stamp_dispatched(&self, message_id: i64, recipient: &str) {
        let conn = self.db();
        conn.execute(
            "UPDATE message_outbox SET dispatched_at = ?4
             WHERE project = ?1 AND recipient = ?2 AND message_id = ?3",
            params![
                self.project,
                recipient,
                message_id,
                chrono::Utc::now().to_rfc3339()
            ],
        )
        .unwrap();
    }

    fn sessions_db(&self) -> Connection {
        let conn = Connection::open(self.dir.join("sessions.db")).unwrap();
        conn.busy_timeout(Duration::from_secs(5)).unwrap();
        conn
    }

    /// Link a session to a card the way the card run path does.
    fn link_card(&self, session: &str, card: &str) {
        self.sessions_db()
            .execute(
                "INSERT OR IGNORE INTO card_sessions (card_id, session_id, created_at)
                 VALUES (?1, ?2, ?3)",
                params![card, session, chrono::Utc::now().to_rfc3339()],
            )
            .unwrap();
    }

    /// Mark a session as a specialist profile directly in the store.
    fn specialize(&self, session: &str) {
        self.sessions_db()
            .execute(
                "UPDATE sessions SET profile_id = 'scout-specialist' WHERE id = ?1",
                params![session],
            )
            .unwrap();
    }

    /// Put a hard spending limit on a card directly in the board store.
    fn limit_card(&self, card: &str, limit: f64) {
        let conn = Connection::open(self.dir.join("board.db")).unwrap();
        conn.busy_timeout(Duration::from_secs(5)).unwrap();
        conn.execute(
            "INSERT INTO spending_cards (id, config) VALUES (?1, ?2)
             ON CONFLICT(id) DO UPDATE SET config = excluded.config",
            params![card, format!(r#"{{"limit_usd":{limit}}}"#)],
        )
        .unwrap();
    }

    /// Store a one-request spending grant for a card, as resume does.
    fn grant_card(&self, card: &str) {
        let conn = Connection::open(self.dir.join("board.db")).unwrap();
        conn.busy_timeout(Duration::from_secs(5)).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO spending_grants VALUES (?1)",
            params![card],
        )
        .unwrap();
    }

    fn grants_left(&self) -> i64 {
        let conn = Connection::open(self.dir.join("board.db")).unwrap();
        conn.busy_timeout(Duration::from_secs(5)).unwrap();
        conn.query_row("SELECT COUNT(*) FROM spending_grants", [], |row| row.get(0))
            .unwrap()
    }

    fn allow(&self, agent: &str, tool: &str) {
        let mut permissions = PermissionSet::new(ToolPermission::Deny);
        permissions
            .rules
            .push(ToolRule::legacy(tool, ToolPermission::Allow));
        self.controller()
            .permissions
            .set(agent, &permissions)
            .unwrap();
    }

    fn wait_for_requests(&self, seen: &Arc<Mutex<Vec<Value>>>, count: usize) {
        let deadline = Instant::now() + TEST_WAIT;
        loop {
            if seen.lock().unwrap().len() >= count {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "provider never received {count} requests"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn answer(text: &str) -> Value {
    json!({"choices":[{"message":{"content":text}}],
        "usage":{"prompt_tokens":4,"completion_tokens":3,"cost":0.02}})
}

fn tool_call(name: &str, args: Value) -> Value {
    json!({"choices":[{"message":{"tool_calls":[{"id":"call-0","type":"function",
        "function":{"name":name,"arguments":args.to_string()}}]}}],
        "usage":{"prompt_tokens":4,"completion_tokens":3,"cost":0.02}})
}

#[test]
fn an_operator_dm_runs_one_coordination_turn_and_is_never_replayed() {
    let f = Fixture::named("wake-dm-turn");
    let seen = f.provider(vec![answer("Acknowledged.")]);
    let id = f.seeded_dm("operator", "scout", "ping the fixture", None);
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 1);
    assert!(seen.lock().unwrap()[0]["messages"][1]["content"]
        .as_str()
        .unwrap()
        .contains("ping the fixture"));
    assert!(f.dispatched(id, "scout"));
    // A second sweep never replays the claimed wake.
    let again = f.controller().sweep_wakes().unwrap();
    assert_eq!(again.dispatched, 0, "{again:?}");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn a_channel_mention_wakes_the_addressed_agent() {
    let f = Fixture::named("wake-mention");
    let seen = f.provider(vec![answer("On it.")]);
    f.post(
        "/api/messages/channels",
        json!({"project":f.project,"action":"create","name":"team"}),
    );
    for agent in ["scout", "peer"] {
        f.post(
            "/api/messages/channels",
            json!({"project":f.project,"action":"add","name":"team","agent":agent}),
        );
    }
    f.post(
        "/api/messages",
        json!({"project":f.project,"channel":"team","body":"For information only"}),
    );
    assert_eq!(f.controller().sweep_wakes().unwrap().dispatched, 0);
    f.post("/api/messages", json!({"project":f.project,"channel":"team","body":"@scout review this","mentions":["scout"]}));
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 1);
    assert!(seen.lock().unwrap()[0]["messages"][1]["content"]
        .as_str()
        .unwrap()
        .contains("channel_mention"));
}

#[test]
fn a_legacy_inbox_hint_without_an_outbox_row_never_dispatches() {
    let f = Fixture::named("wake-legacy");
    let seen = f.provider(vec![answer("unused")]);
    let id = f.seeded_dm("operator", "scout", "old hint", None);
    // The legacy best-effort path only: an inbox row with a wake hint.
    f.db()
        .execute(
            "INSERT INTO m4_inbox(project, worker, id, wake_at) VALUES (?1, ?2, ?3, ?4)",
            params![f.project, "scout", id, chrono::Utc::now().timestamp()],
        )
        .unwrap();
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 0, "{report:?}");
    assert_eq!(seen.lock().unwrap().len(), 0);
}

#[test]
fn a_live_run_receives_the_message_at_a_safe_boundary() {
    let f = Fixture::named("wake-inject");
    let seen = f.provider(vec![answer("unused")]);
    let session = f
        .controller()
        .sessions
        .create("scout", &f.project, "watch")
        .unwrap();
    f.controller()
        .sessions
        .set_status(&session.id, SessionStatus::Running)
        .unwrap();
    let id = f.seeded_dm("operator", "scout", "quiet ping", None);
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.injected, 1, "{report:?}");
    assert_eq!(report.dispatched, 0);
    assert_eq!(seen.lock().unwrap().len(), 0);
    assert!(f.dispatched(id, "scout"));
    // Delivery went through the session injection seam, at a turn boundary.
    let injections = f.controller().sessions.injections(&session.id).unwrap();
    assert_eq!(injections.len(), 1);
    assert_eq!(injections[0].kind, InjectionKind::Queue);
    assert_eq!(injections[0].state, InjectionState::Pending);
    assert!(injections[0].text.contains("quiet ping"));
}

#[test]
fn the_peer_wake_cap_blocks_the_excess_and_the_operator_is_exempt() {
    let f = Fixture::named("wake-cap");
    let seen = f.provider(vec![answer("ok")]);
    for i in 0..10 {
        // Already-dispatched capacity rows: the rolling hour counts actual
        // dispatches by dispatched_at, never merely created rows.
        f.outbox(900 + i, "scout", "agent", 1, true);
        f.stamp_dispatched(900 + i, "scout");
    }
    let id = f.seeded_dm("peer", "scout", "eleventh", None);
    f.outbox(id, "scout", "agent", 1, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.left_unread, 1, "{report:?}");
    assert_eq!(report.dispatched, 0);
    assert_eq!(seen.lock().unwrap().len(), 0);
    assert!(!f.dispatched(id, "scout"));
    // Trusted operator provenance bypasses the peer cap.
    let exempt = f.seeded_dm("operator", "scout", "exempt", None);
    f.outbox(exempt, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 1);
    assert!(f.dispatched(exempt, "scout"));
}

#[test]
fn a_sender_name_is_not_operator_provenance() {
    let f = Fixture::named("wake-provenance");
    let seen = f.provider(vec![answer("ok")]);
    for i in 0..10 {
        f.outbox(900 + i, "scout", "agent", 1, true);
        f.stamp_dispatched(900 + i, "scout");
    }
    // The payload sender reads "operator", but the trusted enqueue path
    // marked it an agent wake: the cap applies.
    let forged = f.seeded_dm("operator", "scout", "forged", None);
    f.outbox(forged, "scout", "agent", 1, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.left_unread, 1, "{report:?}");
    assert_eq!(report.dispatched, 0);
    assert_eq!(seen.lock().unwrap().len(), 0);
}

#[test]
fn peer_chains_stop_at_four_hops() {
    let f = Fixture::named("wake-hops");
    let seen = f.provider(vec![answer("ok")]);
    let under_cap = f.seeded_dm("peer", "scout", "hop three", None);
    f.outbox(under_cap, "scout", "agent", 3, true);
    let over_cap = f.seeded_dm("peer", "scout", "hop five", None);
    f.outbox(over_cap, "scout", "agent", 4, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    assert_eq!(report.left_unread, 1, "{report:?}");
    assert!(f.dispatched(under_cap, "scout"));
    // The hop-exhausted row is retired, not turned into an inference: it is
    // stamped so it can never occupy the pending window again.
    assert!(f.dispatched(over_cap, "scout"));
    f.wait_for_requests(&seen, 1);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "the retired row reached inference"
    );
    assert!(seen.lock().unwrap()[0]["messages"][1]["content"]
        .as_str()
        .unwrap()
        .contains("hop three"));
}

#[test]
fn a_cancelled_wake_is_not_dispatched() {
    let f = Fixture::named("wake-cancel");
    let seen = f.provider(vec![answer("unused")]);
    let id = f.seeded_dm("operator", "scout", "never mind", None);
    f.outbox(id, "scout", "operator", 0, true);
    assert!(f.controller().cancel_wake(&f.project, "scout", id).unwrap());
    let report = f.controller().sweep_wakes().unwrap();
    // Cancelled rows are excluded from pending entirely: no dispatch, no
    // claim, and they cannot occupy the backlog window.
    assert_eq!(report.dispatched, 0, "{report:?}");
    assert_eq!(report.injected, 0);
    assert_eq!(seen.lock().unwrap().len(), 0);
    assert!(!f.dispatched(id, "scout"));
}

#[test]
fn concurrent_sweeps_inject_the_wake_once() {
    let f = Fixture::named("wake-concurrent");
    let seen = f.provider(vec![answer("unused")]);
    let session = f
        .controller()
        .sessions
        .create("scout", &f.project, "watch")
        .unwrap();
    f.controller()
        .sessions
        .set_status(&session.id, SessionStatus::Running)
        .unwrap();
    let id = f.seeded_dm("operator", "scout", "race me", None);
    f.outbox(id, "scout", "operator", 0, true);
    let c1 = f.controller().clone();
    let c2 = f.controller().clone();
    let (r1, r2) = std::thread::scope(|s| {
        let h1 = s.spawn(move || c1.sweep_wakes().unwrap());
        let h2 = s.spawn(move || c2.sweep_wakes().unwrap());
        (h1.join().unwrap(), h2.join().unwrap())
    });
    assert_eq!(r1.injected + r2.injected, 1, "{r1:?} {r2:?}");
    assert!(f.dispatched(id, "scout"));
    let injections = f.controller().sessions.injections(&session.id).unwrap();
    assert_eq!(injections.len(), 1);
    assert!(injections[0].text.contains("race me"));
    assert_eq!(seen.lock().unwrap().len(), 0);
}

#[test]
fn a_busy_agent_still_enforces_peer_limits_before_injection() {
    let f = Fixture::named("wake-busy-caps");
    let seen = f.provider(vec![answer("unused")]);
    let session = f
        .controller()
        .sessions
        .create("scout", &f.project, "watch")
        .unwrap();
    f.controller()
        .sessions
        .set_status(&session.id, SessionStatus::Running)
        .unwrap();
    // A deep chain wakes nobody, live or not.
    let deep = f.seeded_dm("peer", "scout", "too deep", None);
    f.outbox(deep, "scout", "agent", 4, true);
    // An ordinary peer wake over the hourly budget stays unread too.
    for i in 0..10 {
        f.outbox(800 + i, "scout", "agent", 1, true);
        f.stamp_dispatched(800 + i, "scout");
    }
    let capped = f.seeded_dm("peer", "scout", "over budget", None);
    f.outbox(capped, "scout", "agent", 1, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.left_unread, 2, "{report:?}");
    assert_eq!(report.injected, 0);
    assert_eq!(report.dispatched, 0);
    assert!(!f.dispatched(capped, "scout"));
    // The hop-exhausted row is retired, not woken: stamped terminal, no
    // inference, and it cannot block the pending window again.
    assert!(f.dispatched(deep, "scout"));
    let injections = f.controller().sessions.injections(&session.id).unwrap();
    assert!(injections.is_empty());
    assert_eq!(seen.lock().unwrap().len(), 0);
}

#[test]
fn operator_delivery_is_not_starved_by_a_capped_backlog() {
    let f = Fixture::named("wake-starvation");
    let seen = f.provider(vec![answer("ok")]);
    // Over 50 hop-exhausted peer rows: more than the pending window.
    for i in 0..60 {
        f.outbox(700 + i, "scout", "agent", 4, true);
    }
    let operator_wake = f.seeded_dm("operator", "scout", "priority", None);
    f.outbox(operator_wake, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    assert!(f.dispatched(operator_wake, "scout"));
    f.wait_for_requests(&seen, 1);
    // The retired backlog must not block newer peer wakes, even for the
    // same recipient: the window is free for dispatchable work.
    let newer = f.seeded_dm("peer", "scout", "newer peer wake", None);
    f.outbox(newer, "scout", "agent", 1, true);
    let again = f.controller().sweep_wakes().unwrap();
    assert_eq!(again.dispatched, 1, "{again:?}");
    assert!(f.dispatched(newer, "scout"));
    f.wait_for_requests(&seen, 2);
}

#[test]
fn a_card_linked_wake_never_routes_to_an_unrelated_session() {
    let f = Fixture::named("wake-linking");
    let seen = f.provider(vec![answer("I am here.")]);
    let card = f
        .controller()
        .board
        .create_card(&f.project, "linked target", "", 0, &[])
        .unwrap();
    let unrelated = f
        .controller()
        .sessions
        .create("scout", &f.project, "unrelated")
        .unwrap();
    f.controller()
        .sessions
        .set_status(&unrelated.id, SessionStatus::Running)
        .unwrap();
    let id = f.seeded_dm("operator", "scout", "card work", Some(&card.id));
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    // No session is linked to the card: the wake must not land in the
    // unrelated running session; the coordination turn runs instead.
    assert_eq!(report.injected, 0, "{report:?}");
    assert_eq!(report.dispatched, 1);
    let injections = f.controller().sessions.injections(&unrelated.id).unwrap();
    assert!(injections.is_empty());
    f.wait_for_requests(&seen, 1);
}

#[test]
fn worker_concurrency_is_bounded_and_unclaimed_work_stays_pending() {
    let f = Fixture::named("wake-concurrency");
    let (seen, released) = f.blocking_provider();
    let mut ids = Vec::new();
    for i in 0..6 {
        let id = f.seeded_dm("operator", "scout", &format!("bulk {i}"), None);
        f.outbox(id, "scout", "operator", 0, true);
        ids.push(id);
    }
    let report = f.controller().sweep_wakes().unwrap();
    // The bound is process-wide and other tests may hold slots, so assert
    // the invariant: never more turns than the bound, and the deferred
    // remainder stays unclaimed and dispatchable.
    assert!(report.dispatched <= 4, "{report:?}");
    assert_eq!(
        report.dispatched + report.deferred_capacity,
        6,
        "{report:?}"
    );
    for (index, id) in ids.iter().enumerate() {
        assert_eq!(
            f.dispatched(*id, "scout"),
            index < report.dispatched,
            "wake {id} claim state does not match the sweep report"
        );
    }
    *released.lock().unwrap() = true;
    let deadline = Instant::now() + TEST_WAIT;
    while seen.lock().unwrap().len() < report.dispatched {
        assert!(Instant::now() < deadline, "turns never reached inference");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_note_uses_the_authorized_comment_path() {
    let f = Fixture::named("wake-note");
    let seen = f.provider(vec![
        tool_call(
            "conversation_update",
            json!({"action":"note","text":"Recorded the fixture state."}),
        ),
        answer("Noted."),
    ]);
    f.allow("scout", "board_comment");
    let card = f
        .controller()
        .board
        .create_card(&f.project, "note target", "", 0, &[])
        .unwrap();
    let id = f.seeded_dm("operator", "scout", "note this", Some(&card.id));
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 2);
    let events = f.controller().board.events(&card.id).unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.kind == "card.commented" && e.detail.contains("Recorded the fixture state.")),
        "{events:?}"
    );
    assert!(!events.iter().any(|e| e.kind == "wake.note"));
}

#[test]
fn a_note_fails_closed_without_the_policy_grant() {
    let f = Fixture::named("wake-note-deny");
    let seen = f.provider(vec![
        tool_call(
            "conversation_update",
            json!({"action":"note","text":"should not land"}),
        ),
        answer("Denied."),
    ]);
    let card = f
        .controller()
        .board
        .create_card(&f.project, "note target", "", 0, &[])
        .unwrap();
    let id = f.seeded_dm("operator", "scout", "note this", Some(&card.id));
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 2);
    let events = f.controller().board.events(&card.id).unwrap();
    assert!(
        !events.iter().any(|e| e.kind == "card.commented"),
        "{events:?}"
    );
}

#[test]
fn a_reply_answers_the_originating_thread() {
    let f = Fixture::named("wake-reply");
    let seen = f.provider(vec![
        tool_call(
            "conversation_update",
            json!({"action":"reply","text":"pong"}),
        ),
        answer("Replied."),
    ]);
    let id = f.post(
        "/api/messages",
        json!({"project":f.project,"recipient":"scout","body":"ping"}),
    )["id"]
        .as_i64()
        .unwrap();
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 2);
    let conn = f.db();
    let replies: Vec<(i64, String)> = conn
        .prepare("SELECT id, payload FROM m4_messages WHERE payload LIKE '%\"Reply\"%'")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(replies.len(), 1, "{replies:?}");
    let payload: Value = serde_json::from_str(&replies[0].1).unwrap();
    assert_eq!(payload["sender"], "scout");
    assert_eq!(payload["kind"]["Reply"]["question"], id);
    // The reply wakes its sender through the durable inbox.
    let inbox: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM m4_inbox WHERE project = ?1 AND worker = ?2 AND id = ?3",
            params![f.project, "operator", replies[0].0],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(inbox, 1);
}

#[test]
fn the_sweep_does_not_block_on_inference() {
    let f = Fixture::named("wake-nonblocking");
    let (seen, released) = f.blocking_provider();
    let id = f.seeded_dm("operator", "scout", "slow ping", None);
    f.outbox(id, "scout", "operator", 0, true);
    let started = Instant::now();
    let report = f.controller().sweep_wakes().unwrap();
    let elapsed = started.elapsed();
    assert_eq!(report.dispatched, 1, "{report:?}");
    // The sweep returned while the turn's first inference is still running.
    assert!(
        elapsed < Duration::from_secs(20),
        "sweep blocked for {elapsed:?}"
    );
    assert_eq!(seen.lock().unwrap().len(), 0);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "the turn never reached inference"
    );
    // Release the hold so the turn completes and the worker slot frees.
    let (seen, released) = (seen.clone(), released);
    *released.lock().unwrap() = true;
    let deadline = Instant::now() + TEST_WAIT;
    while seen.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "turn never completed");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn an_uncertain_claim_is_never_replayed() {
    let f = Fixture::named("wake-uncertain");
    let seen = f.provider(vec![answer("unused")]);
    let id = f.seeded_dm("operator", "scout", "maybe ran", None);
    f.outbox(id, "scout", "operator", 0, true);
    // Simulate a crash after the claim: dispatched_at stamped, turn unknown.
    f.db()
        .execute(
            "UPDATE message_outbox SET dispatched_at = ?4
         WHERE project = ?1 AND recipient = ?2 AND message_id = ?3",
            params![f.project, "scout", id, chrono::Utc::now().to_rfc3339()],
        )
        .unwrap();
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 0, "{report:?}");
    assert_eq!(report.already_claimed, 0);
    assert_eq!(seen.lock().unwrap().len(), 0);
}

#[test]
fn a_full_provider_defers_the_wake_without_claiming_it() {
    let f = Fixture::named("wake-gate-full");
    let seen = f.provider(vec![answer("late")]);
    let provider_id = f.controller().providers.list().unwrap()[0].id.clone();
    f.controller()
        .gate
        .set_limit(&provider_id, Some(1))
        .unwrap();
    let gate = f.controller().gate.clone();
    let hold = gate.acquire(&provider_id, Duration::ZERO).unwrap();
    let id = f.seeded_dm("operator", "scout", "wait your turn", None);
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    // A proven pre-effect capacity failure defers: no claim, no lost wake.
    assert_eq!(report.deferred_capacity, 1, "{report:?}");
    assert_eq!(report.dispatched, 0);
    assert!(!f.dispatched(id, "scout"));
    drop(hold);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    assert!(f.dispatched(id, "scout"));
    f.wait_for_requests(&seen, 1);
}

#[test]
fn a_card_scoped_wake_injects_into_the_recipient_live_session_on_that_card() {
    let f = Fixture::named("wake-route-card");
    let seen = f.provider(vec![answer("unused")]);
    let card = f
        .controller()
        .board
        .create_card(&f.project, "shared card", "", 0, &[])
        .unwrap();
    let recipient = f
        .controller()
        .sessions
        .create("peer", &f.project, "watch")
        .unwrap();
    f.controller()
        .sessions
        .set_status(&recipient.id, SessionStatus::Running)
        .unwrap();
    f.link_card(&recipient.id, &card.id);
    // The sender's own run context: busy on the same card, sending to peer.
    let sender = f
        .controller()
        .sessions
        .create("scout", &f.project, "send")
        .unwrap();
    let id = f.seeded_dm_scoped(
        "scout",
        "peer",
        "card work",
        Some(&card.id),
        Some(&sender.id),
    );
    f.outbox(id, "peer", "agent", 1, true);
    let report = f.controller().sweep_wakes().unwrap();
    // The recorded session is the sender's, so it must not block routing to
    // the recipient's live session on the same card.
    assert_eq!(report.injected, 1, "{report:?}");
    assert_eq!(report.dispatched, 0);
    let injections = f.controller().sessions.injections(&recipient.id).unwrap();
    assert_eq!(injections.len(), 1);
    assert!(injections[0].text.contains("card work"));
    assert_eq!(seen.lock().unwrap().len(), 0);
}

#[test]
fn a_linked_specialist_session_cannot_receive_wake_injection() {
    let f = Fixture::named("wake-specialist-card");
    let seen = f.provider(vec![answer("ok")]);
    let card = f
        .controller()
        .board
        .create_card(&f.project, "linked card", "", 0, &[])
        .unwrap();
    let session = f
        .controller()
        .sessions
        .create("scout", &f.project, "watch")
        .unwrap();
    f.controller()
        .sessions
        .set_status(&session.id, SessionStatus::Running)
        .unwrap();
    f.link_card(&session.id, &card.id);
    f.specialize(&session.id);
    let id = f.seeded_dm("operator", "scout", "card mail", Some(&card.id));
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    // The recipient profile is enforced even for card matches: a specialist
    // profile disables agent_message, so the coordination turn runs instead.
    assert_eq!(report.injected, 0, "{report:?}");
    assert_eq!(report.dispatched, 1);
    let injections = f.controller().sessions.injections(&session.id).unwrap();
    assert!(injections.is_empty());
    f.wait_for_requests(&seen, 1);
}

#[test]
fn a_session_only_scope_charges_the_resolved_card() {
    let f = Fixture::named("wake-session-only-budget");
    let seen = f.provider(vec![answer("ok")]);
    let card = f
        .controller()
        .board
        .create_card(&f.project, "resolved card", "", 0, &[])
        .unwrap();
    f.limit_card(&card.id, 0.0);
    let sender = f
        .controller()
        .sessions
        .create("scout", &f.project, "send")
        .unwrap();
    f.link_card(&sender.id, &card.id);
    // Session-only scope: the message carries no card; the link lives on the
    // sender's session. Admission must still see the resolved card, so the
    // exhausted card defers the wake instead of incurring free inference.
    let id = f.seeded_dm_scoped("scout", "peer", "metered", None, Some(&sender.id));
    f.outbox(id, "peer", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.deferred_capacity, 1, "{report:?}");
    assert_eq!(report.dispatched, 0);
    assert!(!f.dispatched(id, "peer"));
    assert_eq!(seen.lock().unwrap().len(), 0);
}

#[test]
fn a_saved_ask_policy_fails_closed_on_wake_replies() {
    let f = Fixture::named("wake-ask-reply");
    let seen = f.provider(vec![
        tool_call(
            "conversation_update",
            json!({"action":"reply","text":"should not send"}),
        ),
        answer("Blocked."),
    ]);
    // The normal tool path treats Ask as approval-required; a coordination
    // turn has no approval flow, so a stored Ask must fail closed.
    let mut permissions = PermissionSet::new(ToolPermission::Deny);
    permissions.rules.push(ToolRule::Ordered(OrderedRule {
        tool: "agent_message".into(),
        permission: ToolPermission::Ask,
        project: None,
        literal: true,
        resource: PermissionResource::default(),
    }));
    permissions.order = Some(RuleOrder::LastMatch);
    f.controller()
        .permissions
        .set("scout", &permissions)
        .unwrap();
    let id = f.post(
        "/api/messages",
        json!({"project":f.project,"recipient":"scout","body":"ping"}),
    )["id"]
        .as_i64()
        .unwrap();
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 2);
    let replies: i64 = f
        .db()
        .query_row(
            "SELECT COUNT(*) FROM m4_messages WHERE payload LIKE '%\"Reply\"%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(replies, 0, "an Ask policy still sent a reply for {id}");
}

#[test]
fn wake_usage_is_attributed_to_the_linked_card() {
    let f = Fixture::named("wake-attribution");
    let seen = f.provider(vec![answer("ok"), answer("ok"), answer("ok")]);
    let card = f
        .controller()
        .board
        .create_card(&f.project, "metered card", "", 0, &[])
        .unwrap();
    // Each mock request costs $0.02; a $0.03 card limit admits two and
    // blocks the third, but only if the wake usage is attributed to the
    // card at all.
    f.limit_card(&card.id, 0.03);
    for _ in 0..3 {
        let id = f.seeded_dm("operator", "scout", "metered", Some(&card.id));
        f.outbox(id, "scout", "operator", 0, true);
    }
    for expected in 1..=2 {
        let report = f.controller().sweep_wakes().unwrap();
        assert_eq!(report.dispatched, 1, "{report:?}");
        f.wait_for_requests(&seen, expected);
        std::thread::sleep(Duration::from_millis(300));
    }
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.deferred_capacity, 1, "{report:?}");
    assert_eq!(report.dispatched, 0);
}

#[test]
fn deferred_rows_do_not_starve_other_recipients() {
    let f = Fixture::named("wake-deferred-fairness");
    let seen = f.provider(vec![answer("ok")]);
    let card = f
        .controller()
        .board
        .create_card(&f.project, "exhausted card", "", 0, &[])
        .unwrap();
    f.limit_card(&card.id, 0.0);
    // Fifty operator DMs on the exhausted card fill the first page and
    // defer on every sweep.
    for i in 0..50 {
        let id = f.seeded_dm("operator", "scout", &format!("blocked {i}"), Some(&card.id));
        f.outbox(id, "scout", "operator", 0, true);
    }
    // A newer wake for another recipient with available budget must still
    // be examined.
    let peer_wake = f.seeded_dm("peer", "scout", "peer work", None);
    f.outbox(peer_wake, "scout", "agent", 1, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.deferred_capacity, 50, "{report:?}");
    assert_eq!(report.dispatched, 1, "{report:?}");
    assert!(f.dispatched(peer_wake, "scout"));
    f.wait_for_requests(&seen, 1);
}

#[test]
fn an_operator_session_link_targets_exactly_that_session() {
    let f = Fixture::named("wake-operator-target");
    let seen = f.provider(vec![answer("unused")]);
    let first = f
        .controller()
        .sessions
        .create("scout", &f.project, "first chat")
        .unwrap();
    let second = f
        .controller()
        .sessions
        .create("scout", &f.project, "second chat")
        .unwrap();
    for session in [&first, &second] {
        f.controller()
            .sessions
            .set_status(&session.id, SessionStatus::Running)
            .unwrap();
    }
    let id = f.seeded_dm_scoped("operator", "scout", "targeted", None, Some(&second.id));
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    // Trusted operator origin: the session is an explicit target, not
    // sender context. It must not land in the first chat.
    assert_eq!(report.injected, 1, "{report:?}");
    let injections = f.controller().sessions.injections(&second.id).unwrap();
    assert_eq!(injections.len(), 1);
    let first_injections = f.controller().sessions.injections(&first.id).unwrap();
    assert!(first_injections.is_empty());
    assert_eq!(seen.lock().unwrap().len(), 0);
}

#[test]
fn a_processed_delivery_is_retired_at_claim() {
    let f = Fixture::named("wake-processed-retire");
    let seen = f.provider(vec![answer("unused")]);
    // Ordinary delivery won the race two ways: a recorded read, and a
    // cursor that already passed the message.
    let read = f.seeded_dm("operator", "scout", "read and done", None);
    f.outbox(read, "scout", "operator", 0, true);
    let conn = f.db();
    conn.execute(
        "INSERT INTO message_reads (id, worker, read_at) VALUES (?1, ?2, ?3)",
        params![read, "scout", chrono::Utc::now().to_rfc3339()],
    )
    .unwrap();
    let processed = f.seeded_dm("operator", "scout", "cursor moved", None);
    f.outbox(processed, "scout", "operator", 0, true);
    conn.execute(
        "UPDATE m4_workers SET cursor = ?3 WHERE project = ?1 AND name = ?2",
        params![f.project, "scout", processed],
    )
    .unwrap();
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 0, "{report:?}");
    assert_eq!(report.injected, 0);
    assert_eq!(report.already_claimed, 2, "{report:?}");
    // Both outstanding intents are retired, not dispatched, and never
    // reach inference.
    assert!(f.dispatched(read, "scout"));
    assert!(f.dispatched(processed, "scout"));
    assert_eq!(seen.lock().unwrap().len(), 0);
}

#[test]
fn a_grant_resumes_one_request_without_preflight_consumption() {
    let f = Fixture::named("wake-grant-resume");
    let seen = f.provider(vec![answer("ok")]);
    let card = f
        .controller()
        .board
        .create_card(&f.project, "granted card", "", 0, &[])
        .unwrap();
    f.limit_card(&card.id, 0.0);
    f.grant_card(&card.id);
    let id = f.seeded_dm("operator", "scout", "granted", Some(&card.id));
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    assert!(f.dispatched(id, "scout"));
    // The precheck must not consume the grant: request admission does, and
    // the request must actually reach inference.
    f.wait_for_requests(&seen, 1);
    assert_eq!(
        f.grants_left(),
        0,
        "the grant was not consumed at admission"
    );
}

#[test]
fn a_mid_turn_spending_pause_keeps_the_claim_and_never_replays() {
    let f = Fixture::named("wake-mid-turn-pause");
    let seen = f.provider(vec![
        tool_call(
            "conversation_update",
            json!({"action":"note","text":"Recorded the fixture state."}),
        ),
        answer("Done."),
    ]);
    f.allow("scout", "board_comment");
    let card = f
        .controller()
        .board
        .create_card(&f.project, "granted card", "", 0, &[])
        .unwrap();
    // An exhausted card with a one-request grant: the first paid response
    // lands the note, then the next iteration's admission pauses because
    // the grant was consumed on the first request.
    f.limit_card(&card.id, 0.0);
    f.grant_card(&card.id);
    let id = f.seeded_dm("operator", "scout", "note this", Some(&card.id));
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 1);
    // Let the turn end: the paused iteration fails locally without a
    // request, so the provider must have seen exactly one request.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "the paused turn reached inference again"
    );
    // Raising the limit must not replay the wake: the started turn keeps
    // its claim, so no second note and no repeated spend.
    f.limit_card(&card.id, 1.0);
    let again = f.controller().sweep_wakes().unwrap();
    assert_eq!(again.dispatched, 0, "{again:?}");
    assert!(again.failed.is_empty(), "{again:?}");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(seen.lock().unwrap().len(), 1);
    let events = f.controller().board.events(&card.id).unwrap();
    assert_eq!(
        events.iter().filter(|e| e.kind == "card.commented").count(),
        1,
        "{events:?}"
    );
}

#[test]
fn a_card_scoped_dm_reply_is_direct_not_a_channel_post() {
    let f = Fixture::named("wake-dm-reply-route");
    let seen = f.provider(vec![
        tool_call(
            "conversation_update",
            json!({"action":"reply","text":"pong"}),
        ),
        answer("Replied."),
    ]);
    let card = f
        .controller()
        .board
        .create_card(&f.project, "dm card", "", 0, &[])
        .unwrap();
    let parent = f.seeded_dm("operator", "scout", "question", Some(&card.id));
    // A card-run tool send stamps the card onto the DM's channel scope;
    // the message route is still a direct thread, never a channel.
    let reply = f.seeded_reply(
        "peer",
        "scout",
        "answer",
        parent,
        Some(&card.id),
        Some(&card.id),
        &[],
    );
    f.outbox(reply, "scout", "agent", 1, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 2);
    let conn = f.db();
    let pattern = format!("%\"question\":{reply}%");
    let sent: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM m4_messages WHERE payload LIKE ?1",
            params![pattern],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(sent, 1, "the direct reply was not delivered as a DM");
    // The reply kept the work links of the originating scope and reached
    // the asker's inbox.
    let inbox: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM m4_inbox WHERE project = ?1 AND worker = ?2",
            params![f.project, "peer"],
            |row| row.get(0),
        )
        .unwrap();
    assert!(inbox >= 1);
}

#[test]
fn legacy_overdeep_reply_never_dispatches_as_a_dm_or_blocks_the_next_wake() {
    let f = Fixture::named("wake-overdeep");
    let seen = f.provider(vec![answer("Done.")]);
    let mut id = f.seeded_channel_post("peer", "team", "root", &[], &[]);
    for _ in 0..65 {
        id = f.seeded_reply(
            "peer",
            "scout",
            "nested",
            id,
            None,
            Some("team"),
            &["scout"],
        );
    }
    f.outbox(id, "scout", "operator", 0, true);
    f.post(
        "/api/messages",
        json!({"project":f.project,"recipient":"scout","body":"valid"}),
    );
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert_eq!(report.failed[0].0, id);
    assert!(report.failed[0].1.contains("deeper"), "{report:?}");
    assert_eq!(report.dispatched, 1);
    f.wait_for_requests(&seen, 1);
    assert!(f.controller().sweep_wakes().unwrap().failed.is_empty());
}

#[test]
fn a_reply_to_a_channel_post_is_a_channel_mention() {
    let f = Fixture::named("wake-channel-reply-route");
    let seen = f.provider(vec![
        tool_call(
            "conversation_update",
            json!({"action":"reply","text":"on it"}),
        ),
        answer("Done."),
    ]);
    f.post(
        "/api/messages/channels",
        json!({"project":f.project,"action":"create","name":"team"}),
    );
    for agent in ["scout", "peer"] {
        f.post(
            "/api/messages/channels",
            json!({"project":f.project,"action":"add","name":"team","agent":agent}),
        );
    }
    let post = f.seeded_channel_post("peer", "team", "@scout look", &["scout"], &["scout"]);
    // The waking message is a channel reply, not the post itself: the
    // ancestor chain decides the room.
    let reply = f.seeded_reply(
        "peer",
        "scout",
        "@scout answer",
        post,
        None,
        Some("team"),
        &["scout"],
    );
    f.outbox(reply, "scout", "agent", 1, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 2);
    let conn = f.db();
    let pattern = format!("%\"question\":{reply}%");
    let mut stmt = conn
        .prepare("SELECT id FROM m4_messages WHERE payload LIKE ?1")
        .unwrap();
    let settled: Vec<i64> = stmt
        .query_map(params![pattern], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(settled.len(), 1, "the channel reply was not delivered");
    let settled_id = settled[0];
    // It stayed in the channel: no wake row, and the other member got the
    // inbox-only fanout.
    let wakes: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM message_outbox WHERE message_id = ?1 AND wake = 1",
            params![settled_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(wakes, 0);
    let inbox: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM m4_inbox WHERE project = ?1 AND worker = ?2 AND id = ?3",
            params![f.project, "peer", settled_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(inbox, 1, "the channel member missed the reply");
}

#[test]
fn a_card_scoped_wake_never_injects_into_another_card_session() {
    let f = Fixture::named("wake-route-wrong-card");
    let seen = f.provider(vec![answer("I am here.")]);
    let card = f
        .controller()
        .board
        .create_card(&f.project, "wake card", "", 0, &[])
        .unwrap();
    let other = f
        .controller()
        .board
        .create_card(&f.project, "other card", "", 0, &[])
        .unwrap();
    let recipient = f
        .controller()
        .sessions
        .create("scout", &f.project, "watch")
        .unwrap();
    f.controller()
        .sessions
        .set_status(&recipient.id, SessionStatus::Running)
        .unwrap();
    f.link_card(&recipient.id, &other.id);
    let id = f.seeded_dm("operator", "scout", "wrong card", Some(&card.id));
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    // The recipient's live session belongs to another card: no injection,
    // the coordination turn runs instead.
    assert_eq!(report.injected, 0, "{report:?}");
    assert_eq!(report.dispatched, 1);
    let injections = f.controller().sessions.injections(&recipient.id).unwrap();
    assert!(injections.is_empty());
    f.wait_for_requests(&seen, 1);
}

#[test]
fn unscoped_mail_stays_out_of_a_specialist_run() {
    let f = Fixture::named("wake-specialist");
    let seen = f.provider(vec![answer("ok")]);
    let session = f
        .controller()
        .sessions
        .create("scout", &f.project, "watch")
        .unwrap();
    f.controller()
        .sessions
        .set_status(&session.id, SessionStatus::Running)
        .unwrap();
    f.specialize(&session.id);
    let id = f.seeded_dm("operator", "scout", "unscoped ping", None);
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    // A specialist profile disables agent_message: unscoped mail must not
    // enter that run. The coordination turn runs instead.
    assert_eq!(report.injected, 0, "{report:?}");
    assert_eq!(report.dispatched, 1);
    let injections = f.controller().sessions.injections(&session.id).unwrap();
    assert!(injections.is_empty());
    f.wait_for_requests(&seen, 1);
}

#[test]
fn the_default_orchestrator_recipient_is_dispatched_not_failed() {
    let f = Fixture::named("wake-orchestrator");
    let seen = f.provider(vec![answer("On it.")]);
    let id = f.seeded_dm("operator", "orchestrator", "coordinate", None);
    f.outbox(id, "orchestrator", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    // resolve() never returns the default orchestrator, but transfers.rs
    // accepts it as a recipient: the sweep must not claim it as failed.
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(report.dispatched, 1, "{report:?}");
    assert!(f.dispatched(id, "orchestrator"));
    f.wait_for_requests(&seen, 1);
}

/// A global Allow plus a project-specific Deny: the project rule must win.
fn project_deny_set(project: &str, tool: &str) -> PermissionSet {
    let mut permissions = PermissionSet::new(ToolPermission::Deny);
    permissions.rules.push(ToolRule::Ordered(OrderedRule {
        tool: tool.into(),
        permission: ToolPermission::Allow,
        project: None,
        literal: true,
        resource: PermissionResource::default(),
    }));
    permissions.rules.push(ToolRule::Ordered(OrderedRule {
        tool: tool.into(),
        permission: ToolPermission::Deny,
        project: Some(project.into()),
        literal: true,
        resource: PermissionResource::default(),
    }));
    permissions.order = Some(RuleOrder::LastMatch);
    permissions
}

#[test]
fn a_project_deny_beats_a_global_allow_on_notes() {
    let f = Fixture::named("wake-note-project-deny");
    let seen = f.provider(vec![
        tool_call(
            "conversation_update",
            json!({"action":"note","text":"should not land"}),
        ),
        answer("Blocked."),
    ]);
    f.controller()
        .permissions
        .set("scout", &project_deny_set(&f.project, "board_comment"))
        .unwrap();
    let card = f
        .controller()
        .board
        .create_card(&f.project, "note target", "", 0, &[])
        .unwrap();
    let id = f.seeded_dm("operator", "scout", "note this", Some(&card.id));
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 2);
    let events = f.controller().board.events(&card.id).unwrap();
    assert!(
        !events.iter().any(|e| e.kind == "card.commented"),
        "{events:?}"
    );
}

#[test]
fn a_tool_ceiling_excluding_the_tool_blocks_notes_and_replies() {
    let f = Fixture::named("wake-tool-ceiling");
    let seen = f.provider(vec![
        tool_call(
            "conversation_update",
            json!({"action":"note","text":"should not land"}),
        ),
        answer("Blocked."),
    ]);
    f.allow("scout", "board_comment");
    f.controller()
        .agents
        .upsert(&AgentDefinition {
            name: "scout".into(),
            soul_md: String::new(),
            system_prompt: "Coordinate.".into(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec!["read".into()],
            scope: AgentScope::Project(f.project.clone()),
        })
        .unwrap();
    let card = f
        .controller()
        .board
        .create_card(&f.project, "note target", "", 0, &[])
        .unwrap();
    let id = f.seeded_dm("operator", "scout", "note this", Some(&card.id));
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 2);
    let events = f.controller().board.events(&card.id).unwrap();
    assert!(
        !events.iter().any(|e| e.kind == "card.commented"),
        "{events:?}"
    );
}

#[test]
fn explicit_messaging_restrictions_block_wake_replies() {
    let f = Fixture::named("wake-reply-restriction");
    let seen = f.provider(vec![
        tool_call(
            "conversation_update",
            json!({"action":"reply","text":"should not send"}),
        ),
        answer("Blocked."),
    ]);
    f.controller()
        .permissions
        .set("scout", &project_deny_set(&f.project, "agent_message"))
        .unwrap();
    let id = f.post(
        "/api/messages",
        json!({"project":f.project,"recipient":"scout","body":"ping"}),
    )["id"]
        .as_i64()
        .unwrap();
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 2);
    let replies: i64 = f
        .db()
        .query_row(
            "SELECT COUNT(*) FROM m4_messages WHERE payload LIKE '%\"Reply\"%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(replies, 0, "a denied recipient still sent a reply for {id}");
}

#[test]
fn a_channel_reply_stays_in_the_channel_and_wakes_no_one() {
    let f = Fixture::named("wake-mention-reply");
    let seen = f.provider(vec![
        tool_call(
            "conversation_update",
            json!({"action":"reply","text":"on it"}),
        ),
        answer("Done."),
    ]);
    f.controller()
        .agents
        .upsert(&AgentDefinition {
            name: "helper".into(),
            soul_md: String::new(),
            system_prompt: "Coordinate.".into(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec![],
            scope: AgentScope::Project(f.project.clone()),
        })
        .unwrap();
    f.post(
        "/api/messages/channels",
        json!({"project":f.project,"action":"create","name":"team"}),
    );
    for agent in ["scout", "peer", "helper"] {
        f.post(
            "/api/messages/channels",
            json!({"project":f.project,"action":"add","name":"team","agent":agent}),
        );
    }
    f.post(
        "/api/messages",
        json!({"project":f.project,"channel":"team","body":"@scout look","mentions":["scout"]}),
    );
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 2);
    let conn = f.db();
    let replies: Vec<i64> = conn
        .prepare("SELECT id FROM m4_messages WHERE payload LIKE '%\"Reply\"%'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(replies.len(), 1, "{replies:?}");
    let reply = replies[0];
    // The reply kept its channel scope: every member sees it in the channel.
    let channel: Option<String> = conn
        .query_row(
            "SELECT channel FROM message_scope WHERE id = ?1",
            params![reply],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(channel.as_deref(), Some("team"));
    // No wake row: a channel reply wakes nobody, mentioned or not.
    let wakes: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM message_outbox WHERE message_id = ?1 AND wake = 1",
            params![reply],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(wakes, 0);
    // The author and the third member got inbox-only rows.
    for member in ["peer", "helper"] {
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM m4_inbox WHERE project = ?1 AND worker = ?2 AND id = ?3",
                params![f.project, member, reply],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "{member} missed the channel reply");
    }
    let again = f.controller().sweep_wakes().unwrap();
    assert_eq!(again.dispatched, 0, "{again:?}");
}

#[test]
fn wake_preserves_reply_items_and_partial_text_and_enables_cache_marks() {
    let f = Fixture::named("wake-replay-items");
    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
    let endpoint = format!("http://{}", server.server_addr());
    f.controller()
        .providers
        .create_with_protocol(
            "Mock",
            ProviderKind::Hosted,
            "claude-test",
            Some(&endpoint),
            AuthSource::None,
            ProviderProtocol::Anthropic,
        )
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured = seen.clone();
    let srv = server.clone();
    std::thread::spawn(move || {
        let replies = [
            json!({
                "content": [
                    {"type": "thinking", "thinking": "plan reply", "signature": "sig-wake"},
                    {"type": "text", "text": "Sending reply now."},
                    {"type": "tool_use", "id": "tu-1", "name": "conversation_update", "input": {"action": "reply", "text": "hi back"}}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 10, "output_tokens": 5}
            }),
            json!({
                "content": [{"type": "text", "text": "Done."}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 12, "output_tokens": 3}
            }),
        ];
        for reply in replies {
            let Ok(Some(mut req)) = srv.recv_timeout(TEST_WAIT) else {
                break;
            };
            let body: Value = serde_json::from_reader(req.as_reader()).unwrap();
            captured.lock().unwrap().push(body);
            let _ = req.respond(tiny_http::Response::from_string(reply.to_string()));
        }
    });
    let id = f.seeded_dm("operator", "scout", "hello", None);
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 2);
    server.unblock();
    let seen = seen.lock().unwrap();
    assert!(
        seen[0].to_string().contains("cache_control"),
        "multi-turn wake must not set one_shot: {}",
        seen[0]
    );
    let assistant = seen[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("assistant message in turn 2");
    assert_eq!(assistant["content"][0]["type"], "thinking");
    assert_eq!(assistant["content"][0]["signature"], "sig-wake");
    assert_eq!(assistant["content"][1]["type"], "text");
    assert_eq!(assistant["content"][1]["text"], "Sending reply now.");
}

#[test]
fn cancel_wake_returns_false_after_dispatch_and_wake_action_uses_resolved_card() {
    let f = Fixture::named("wake-cancel-and-resolved-card");
    f.allow("scout", "board_comment");
    let card = f
        .controller()
        .board
        .create_card(&f.project, "resolved target", "", 0, &[])
        .unwrap();
    let session = f
        .controller()
        .sessions
        .create("peer", &f.project, "sender")
        .unwrap();
    f.controller()
        .sessions
        .link_card(&card.id, &session.id)
        .unwrap();
    let seen = f.provider(vec![
        tool_call(
            "conversation_update",
            json!({"action": "note", "text": "resolved card note"}),
        ),
        answer("noted"),
    ]);
    let id = f.seeded_dm_scoped("peer", "scout", "note this card", None, Some(&session.id));
    f.outbox(id, "scout", "operator", 0, true);
    let report = f.controller().sweep_wakes().unwrap();
    assert_eq!(report.dispatched, 1, "{report:?}");
    f.wait_for_requests(&seen, 2);

    assert!(
        !f.controller().cancel_wake(&f.project, "scout", id).unwrap(),
        "cancel_wake must return false after dispatched_at is set"
    );
    let cancelled: i64 = f
        .db()
        .query_row(
            "SELECT COUNT(*) FROM wake_cancel WHERE project = ?1 AND worker = 'scout' AND message_id = ?2",
            params![f.project, id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cancelled, 0);

    let events = f.controller().board.events(&card.id).unwrap();
    assert!(
        events.iter().any(|e| e.kind == "card.commented"),
        "expected note on resolved card {}, got {events:?}",
        card.id
    );
}
