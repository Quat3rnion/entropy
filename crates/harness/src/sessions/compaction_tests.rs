use super::*;
use crate::{controller::Controller, server::Api};

struct State(std::path::PathBuf);

impl Drop for State {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn get(api: &Api, path: &str) -> Value {
    let (status, body) = api.handle("GET", path, "");
    assert_eq!(status, 200, "GET {path}: {body}");
    serde_json::from_str(&body).unwrap()
}

fn compact(sessions: &SessionRegistry, id: &str, before: usize, after: usize) {
    crate::harness_notice::record(
        Some((sessions, id)),
        crate::harness_notice::HarnessNoticeKind::Compaction {
            before_tokens: before,
            after_tokens: after,
        },
    )
    .unwrap();
}

fn totals(backend: &str) {
    let state = State(Controller::scratch("compaction-totals"));
    crate::storage::configure(&state.0, backend, &[]).unwrap();
    let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
    let (board, sessions) = (&api.controller.board, &api.controller.sessions);
    let project = board.create_project("Compactions").unwrap().id;
    let other = board.create_project("Other").unwrap().id;
    let card = |project: &str, title: &str| {
        let card = board.create_card(project, title, "body", 0, &[]).unwrap();
        (card.id.clone(), card)
    };
    let (long, long_card) = card(&project, "Two runs");
    let (short, short_card) = card(&project, "One run without a compaction");
    let (foreign, foreign_card) = card(&other, "Another project");

    let first = sessions.create_card_profile("worker", &long_card).unwrap();
    let second = sessions.create_card_profile("worker", &long_card).unwrap();
    let quiet = sessions.create_card_profile("worker", &short_card).unwrap();
    let away = sessions
        .create_card_profile("worker", &foreign_card)
        .unwrap();
    // A subagent of the first run, and a subagent of that subagent.
    let (child, _) = sessions
        .create_child("reader", &first, "Read", Some(&long), "c1", "Read")
        .unwrap();
    let (nested, _) = sessions
        .create_child("reader", &child, "Read more", Some(&long), "c2", "Read")
        .unwrap();

    compact(sessions, &first.id, 393_000, 7_000);
    compact(sessions, &first.id, 120_000, 9_000);
    compact(sessions, &child.id, 80_000, 5_000);
    compact(sessions, &nested.id, 70_000, 4_000);
    compact(sessions, &second.id, 60_000, 3_000);
    compact(sessions, &away.id, 50_000, 2_000);
    // Other notices, ordinary text and a damaged row are not compactions.
    sessions
        .append(
            &quiet.id,
            "harness_notice",
            r#"{"id":"p1","kind":"plugin","event":"tool_call","outcome":"blocked"}"#,
        )
        .unwrap();
    sessions
        .append(&quiet.id, "harness_notice", "not JSON")
        .unwrap();
    sessions
        .append(
            &quiet.id,
            "assistant",
            r#"{"id":"a1","kind":"compaction","before_tokens":2,"after_tokens":1}"#,
        )
        .unwrap();

    // One session: the total of that session only, in order, with the time.
    let detail = get(&api, &format!("/api/sessions/{}", first.id));
    assert_eq!(detail["id"], first.id.as_str());
    assert_eq!(detail["compactions"]["total"], 2, "{detail}");
    let entries = detail["compactions"]["entries"].as_array().unwrap();
    assert_eq!(entries[0]["before_tokens"], 393_000);
    assert_eq!(entries[0]["after_tokens"], 7_000);
    assert_eq!(entries[1]["before_tokens"], 120_000);
    assert!(entries[0]["at"]
        .as_str()
        .unwrap()
        .parse::<DateTime<Utc>>()
        .is_ok());
    assert!(!entries[0]["id"].as_str().unwrap().is_empty());
    assert_eq!(
        get(&api, &format!("/api/sessions/{}", quiet.id))["compactions"],
        json!({"total": 0, "entries": []})
    );

    // Cards: all runs, with the subagents counted in the run that started them.
    let context = get(&api, &format!("/api/projects/{project}/context"));
    let cards = context["compactions"].as_object().unwrap();
    assert_eq!(cards.keys().collect::<Vec<_>>(), [&long], "{context}");
    assert_eq!(cards[&long]["total"], 5);
    let runs = cards[&long]["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0]["session_id"], first.id.as_str());
    assert_eq!(runs[0]["count"], 4);
    assert_eq!(runs[1]["session_id"], second.id.as_str());
    assert_eq!(runs[1]["count"], 1);
    assert!(runs[0]["started_at"].is_string());
    let elsewhere = get(&api, &format!("/api/projects/{other}/context"));
    assert_eq!(elsewhere["compactions"][&foreign]["total"], 1);
    assert_eq!(elsewhere["compactions"].as_object().unwrap().len(), 1);
    let _ = &short;

    // A rewind takes its rows out of both totals; a redo brings them back.
    let rows = sessions.transcript(&first.id).unwrap();
    let boundary = rows
        .iter()
        .rfind(|row| row.role == "harness_notice")
        .unwrap()
        .index;
    sessions
        .mark_reverted(&first.id, "rewind", Some(boundary), "{}")
        .unwrap();
    let detail = get(&api, &format!("/api/sessions/{}", first.id));
    assert_eq!(detail["compactions"]["total"], 1, "{detail}");
    assert_eq!(
        detail["compactions"]["entries"][0]["before_tokens"],
        393_000
    );
    let context = get(&api, &format!("/api/projects/{project}/context"));
    assert_eq!(context["compactions"][&long]["total"], 4, "{context}");
    sessions.mark_redone(&first.id, "rewind").unwrap();
    let detail = get(&api, &format!("/api/sessions/{}", first.id));
    assert_eq!(detail["compactions"]["total"], 2, "{detail}");

    // The list of sessions stays small.
    let list = get(&api, &format!("/api/sessions?project={project}"));
    assert!(list
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row.get("compactions").is_none()));
}

#[test]
fn compaction_totals_cover_sessions_runs_and_subagents() {
    totals("sqlite");
}

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[test]
fn compaction_totals_cover_sessions_runs_and_subagents_surreal() {
    totals("surreal-embedded");
}

/// The board reads the totals at each poll, so the count must not read the
/// text of ordinary transcript rows.
#[test]
fn the_board_count_reads_only_notice_rows() {
    let store = SqliteSessionRegistry::open_in_memory().unwrap();
    let conn = store.lock().unwrap();
    let plan: Vec<String> = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {CARD_COMPACTIONS}"))
        .unwrap()
        .query_map(["project"], |row| row.get(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        plan.iter().any(|step| step.contains("transcript_notices")),
        "{plan:?}"
    );
}
