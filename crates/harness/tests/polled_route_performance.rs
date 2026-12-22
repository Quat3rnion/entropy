//! The routes that the panel polls, and the timer sweeps, must not do work that
//! grows with history they do not need. These tests assert query plans, row
//! counts and equal results, not wall-clock time.

use chrono::{Duration, Utc};
use harness::controller::Controller;
use harness::server::Api;
use harness::usage::{UsageDetails, UsageRecord, UsageSample};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

struct Fixture {
    dir: PathBuf,
    controller: Arc<Controller>,
    api: Api,
}

fn fixture(name: &str) -> Fixture {
    let dir = Controller::scratch(name);
    let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let api = Api::new(controller.clone());
    Fixture {
        dir,
        controller,
        api,
    }
}

impl Fixture {
    fn db(&self, name: &str) -> Connection {
        Connection::open(self.dir.join(name)).unwrap()
    }

    fn get(&self, path: &str) -> Value {
        let (status, body) = self.api.handle("GET", path, "");
        assert_eq!(status, 200, "{path}: {body}");
        serde_json::from_str(&body).unwrap()
    }

    fn card(&self) -> (String, String) {
        let project = self.controller.board.create_project("load").unwrap();
        let card = self
            .controller
            .board
            .create_card(&project.id, "one", "body", 1, &[])
            .unwrap();
        (project.id, card.id)
    }
}

fn plan(db: &Connection, sql: &str) -> String {
    let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let binds = vec!["x"; stmt.parameter_count()];
    let rows = stmt
        .query_map(rusqlite::params_from_iter(binds), |row| {
            row.get::<_, String>(3)
        })
        .unwrap();
    rows.map(Result::unwrap).collect::<Vec<_>>().join("\n")
}

fn assert_uses(db: &Connection, sql: &str, index: &str) {
    let plan = plan(db, sql);
    assert!(plan.contains(index), "{sql}\n{plan}");
}

#[test]
fn card_event_reads_use_the_card_index() {
    let f = fixture("perf-events");
    let db = f.db("board.db");
    for sql in [
        "SELECT seq, at, card_id, kind, detail FROM events WHERE card_id = ?1 ORDER BY seq ASC",
        "SELECT kind FROM events WHERE card_id = ?1
         AND kind IN ('dispatch.hold', 'dispatch.hold_cleared') ORDER BY seq DESC LIMIT 1",
        "SELECT p.card, (SELECT at FROM events WHERE card_id=p.card AND kind='publish.pr_open'
         ORDER BY rowid LIMIT 1) FROM card_publications p",
    ] {
        assert_uses(&db, sql, "events_card");
    }
}

#[test]
fn the_forge_sweep_does_not_read_a_linked_publication_again() {
    let f = fixture("perf-forge-links");
    let (project, card) = f.card();
    let now = Utc::now().to_rfc3339();
    f.db("forge.db")
        .execute(
            "INSERT INTO forge_links (id,card_id,project_id,kind,gitlab_project,iid,web_url,title,state,created_at,updated_at)
             VALUES ('flnk-published-att-1',?1,?2,'merge_request','group/repo',1,'https://example.invalid/1','t','opened',?3,?3)",
            params![card, project, now],
        )
        .unwrap();
    // A payload that cannot be decoded shows whether the sweep reads the row.
    f.db("board.db")
        .execute(
            "INSERT INTO card_publications VALUES (?1,'att-1',0,?2,'{\"number\":1}')",
            params![card, now],
        )
        .unwrap();
    f.controller.sweep_forge_feed(Utc::now()).unwrap();
}

#[test]
fn transcript_reads_use_a_session_index() {
    let f = fixture("perf-transcript");
    let db = f.db("sessions.db");
    for (sql, index) in [
        (
            "SELECT at, role, text, id FROM transcript WHERE session_id = ?1 ORDER BY id",
            "transcript_session",
        ),
        (
            "SELECT text FROM transcript WHERE session_id = ?1 AND role = 'assistant'
             AND rewind_id IS NULL ORDER BY id DESC LIMIT 1",
            "transcript_session",
        ),
        (
            "SELECT id FROM injections WHERE session_id = ?1",
            "injections_session",
        ),
        (
            "SELECT session_id FROM card_sessions WHERE card_id = ?1",
            "card_sessions_card",
        ),
    ] {
        assert_uses(&db, sql, index);
    }
}

#[test]
fn the_project_summary_does_not_load_event_text() {
    let f = fixture("perf-summary");
    let (project, card) = f.card();
    let newest = (Utc::now() + Duration::hours(1)).to_rfc3339();
    // A detail that is not text fails any read that loads it.
    f.db("board.db")
        .execute(
            "INSERT INTO events (at, card_id, kind, detail) VALUES (?1, ?2, 'probe', x'00')",
            params![newest, card],
        )
        .unwrap();
    let rows = f.get("/api/projects/summary");
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == project.as_str())
        .unwrap();
    assert!(row["errors"].get("events").is_none(), "{row}");
    let at: chrono::DateTime<Utc> = row["last_activity_at"].as_str().unwrap().parse().unwrap();
    assert_eq!(at.to_rfc3339(), newest);
    assert_eq!(row["cards"]["by_status"]["draft"], 1, "{row}");
}

fn add_runs(db: &Connection, prefix: &str, count: usize, state: &str, start: i64) {
    let terminal = (state == "terminated").then_some("completed");
    for n in 0..count {
        let at =
            (Utc::now() - Duration::days(30) + Duration::seconds(start + n as i64)).to_rfc3339();
        db.execute(
            "INSERT INTO worker_runs (id, card_id, attempt_id, worker, state, terminal, started_at, last_heartbeat)
             VALUES (?1, 'card-x', ?1, 'w', ?2, ?3, ?4, ?4)",
            params![format!("{prefix}-{n}"), state, terminal, at],
        )
        .unwrap();
    }
}

#[test]
fn the_run_list_keeps_every_open_run_and_the_newest_finished_ones() {
    let f = fixture("perf-runs");
    let db = f.db("lifecycle.db");
    let tx = db.unchecked_transaction().unwrap();
    // The open runs are older than every finished run.
    add_runs(&tx, "active", 2, "active", 0);
    add_runs(&tx, "stale", 1, "stale", 10);
    add_runs(&tx, "done", 3000, "terminated", 100);
    tx.commit().unwrap();
    let ids = |path: &str| {
        f.get(path)
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let listed = ids("/api/runs");
    assert_eq!(listed.len(), 3 + 200);
    assert_eq!(listed[0], "done-2999");
    assert_eq!(listed[199], "done-2800");
    for open in ["active-0", "active-1", "stale-0"] {
        assert!(listed.iter().any(|id| id == open), "{open}");
    }
    assert_eq!(ids("/api/runs?finished=250").len(), 3 + 250);
    assert_eq!(ids("/api/runs?finished=5000").len(), 3003);
    assert_eq!(ids("/api/runs?attempt=done-5"), ["done-5"]);
    let (status, _) = f.api.handle("GET", "/api/runs?finished=all", "");
    assert_eq!(status, 400);
    for sql in [
        "SELECT id FROM worker_runs WHERE attempt_id=?1 ORDER BY rowid DESC LIMIT 1",
        "SELECT id FROM worker_runs WHERE card_id = ?1 ORDER BY rowid DESC LIMIT 1",
    ] {
        assert_uses(&db, sql, "worker_runs_");
    }
    assert_uses(
        &db,
        "SELECT id FROM worker_runs WHERE terminal IS NULL AND state IN ('active','stale')",
        "worker_runs_open",
    );
}

/// A small fixed generator, so that a failure repeats.
struct Random(u64);

impl Random {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % bound
    }
}

struct Row {
    agent: usize,
    session: usize,
    sample: UsageSample,
    estimated: bool,
}

fn record_usage(f: &Fixture, project: &str, card: Option<&str>, priced_only: bool) -> Vec<Row> {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let start = Utc::now() - Duration::hours(1);
    (0..400)
        .map(|n| {
            let row = Row {
                agent: random.next(3) as usize,
                session: random.next(4) as usize,
                sample: UsageSample {
                    input_tokens: random.next(1_000_000),
                    output_tokens: random.next(1_000_000),
                    cache_read_tokens: random.next(1_000_000),
                    cache_write_tokens: random.next(1_000_000),
                    cost: (priced_only || random.next(10) != 0)
                        .then(|| random.next(1_000_000_000) as f64 / 7e9),
                    latency_ms: random.next(10_000),
                },
                estimated: random.next(8) == 0,
            };
            f.controller
                .usage
                .record_with_details(
                    &UsageRecord {
                        id: format!("request-{n:04}"),
                        session_id: format!("session-{}", row.session),
                        attempt_id: "attempt".into(),
                        agent: format!("agent-{}", row.agent),
                        model: "model".into(),
                        sample: row.sample.clone(),
                        recorded_at: start + Duration::seconds(n),
                    },
                    &UsageDetails {
                        project_id: Some(project.into()),
                        card_id: card.map(str::to_string),
                        estimated: row.estimated,
                        requests: 1,
                        ..Default::default()
                    },
                )
                .unwrap();
            row
        })
        .collect()
}

/// The totals as a row-by-row sum in insertion order, as the ledger always
/// computed them.
fn expected(rows: &[&Row]) -> Value {
    let sum = |field: fn(&UsageSample) -> u64| rows.iter().map(|r| field(&r.sample)).sum::<u64>();
    let cost = rows
        .iter()
        .try_fold(0.0f64, |total, r| r.sample.cost.map(|c| total + c))
        .filter(|_| !rows.is_empty());
    let mut totals = json!({
        "input_tokens": sum(|s| s.input_tokens),
        "output_tokens": sum(|s| s.output_tokens),
        "cache_read_tokens": sum(|s| s.cache_read_tokens),
        "cache_write_tokens": sum(|s| s.cache_write_tokens),
        "latency_ms": sum(|s| s.latency_ms),
        "records": rows.len(),
        "cost": cost,
        "api_equivalent_cost": null,
    });
    if rows.iter().any(|r| r.estimated) {
        totals["estimated"] = json!(true);
    }
    totals
}

#[test]
fn usage_totals_equal_the_row_by_row_sum() {
    for priced_only in [false, true] {
        let f = fixture("perf-usage");
        let rows = record_usage(&f, "project", None, priced_only);
        let all: Vec<_> = rows.iter().collect();
        assert_eq!(f.get("/api/usage"), expected(&all));
        for agent in 0..3 {
            let some: Vec<_> = rows.iter().filter(|r| r.agent == agent).collect();
            assert_eq!(
                f.get(&format!("/api/usage?agent=agent-{agent}")),
                expected(&some)
            );
        }
        for session in 0..4 {
            let some: Vec<_> = rows.iter().filter(|r| r.session == session).collect();
            assert_eq!(
                f.get(&format!("/api/usage?session=session-{session}")),
                expected(&some)
            );
        }
        assert_eq!(f.get("/api/usage?agent=nobody"), expected(&[]));
    }
}

#[test]
fn card_spending_equals_the_row_by_row_sum_and_keeps_limits() {
    let f = fixture("perf-spending");
    let (project, card) = f.card();
    let other = f
        .controller
        .board
        .create_card(&project, "two", "body", 1, &[])
        .unwrap();
    let rows = record_usage(&f, &project, Some(&card), true);
    let total = rows
        .iter()
        .fold(0.0f64, |total, r| total + r.sample.cost.unwrap());
    let view = f.get(&format!("/api/projects/{project}/spending/cards"));
    assert_eq!(view[&card]["spend"]["known_usd"], json!(total), "{view}");
    assert_eq!(view[&card]["spend"]["priced_calls"], 400);
    assert_eq!(view[&card]["warning"], false);
    assert_eq!(view[&other.id]["spend"]["priced_calls"], 0);
    let (status, body) = f.api.handle(
        "PUT",
        &format!("/api/cards/{card}/spending"),
        &json!({"limit_usd": total}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let view = f.get(&format!("/api/projects/{project}/spending/cards"));
    assert_eq!(view[&card]["warning"], true, "{view}");
    assert_uses(
        &f.db("usage.db"),
        "SELECT id FROM usage_records WHERE project_id = ?1 AND recorded_at < ?2
         ORDER BY recorded_at, id",
        "usage_records_project",
    );
}

#[test]
fn the_named_agent_routes_refuse_a_bare_model_name() {
    let f = fixture("perf-agent-model");
    f.controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let owner = f
        .controller
        .auth
        .authenticate("owner", "fixture-password")
        .unwrap()
        .unwrap()
        .token;
    let send = |method: &str, path: &str, body: &Value| {
        f.api
            .handle_with_auth(method, path, &body.to_string(), Some(&owner))
    };
    let mut agent = json!({"name": "reviewer", "soul_md": "s", "system_prompt": "p",
        "model": "bare-model", "tool_allow": [], "scope": "global"});
    let create = "/api/agents/definitions/global/create";
    let (status, body) = send("POST", create, &agent);
    assert_eq!(status, 400, "{body}");
    agent["model"] = json!("");
    assert_eq!(send("POST", create, &agent).0, 201);
    agent["model"] = json!("bare-model");
    let (status, body) = send("PATCH", "/api/agents/definitions", &agent);
    assert_eq!(status, 400, "{body}");
    // A value that is stored already stays valid for other edits.
    agent["name"] = json!("legacy");
    f.controller
        .agents
        .upsert_global(&serde_json::from_value(agent.clone()).unwrap())
        .unwrap();
    agent["system_prompt"] = json!("changed");
    let (status, body) = send("PATCH", "/api/agents/definitions", &agent);
    assert_eq!(status, 200, "{body}");
}
