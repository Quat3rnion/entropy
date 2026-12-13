// 6.04: the inbox is paged and counted by the controller, never downloaded whole
// to count it; an unknown kind stays unknown and is never called successful;
// equal timestamps page without skips; the delivery cursor and history survive.
use harness::{controller::Controller, notifications::NotificationKind, server::Api};
use serde_json::{json, Value};
use std::sync::Arc;

struct State(std::path::PathBuf);

impl State {
    fn new() -> Self {
        let dir = Controller::scratch("m106");
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

fn open(state: &State, backend: &str) -> Api {
    std::fs::write(
        state.0.join("storage.toml"),
        format!("backend = '{backend}'\n"),
    )
    .unwrap();
    Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()))
}

#[test]
fn unknown_kind_round_trips_and_known_kinds_keep_their_labels() {
    // Known kinds keep the exact lowercase strings the controller has always written.
    for (label, kind) in [
        ("dispatched", NotificationKind::Dispatched),
        ("completed", NotificationKind::Completed),
        ("question", NotificationKind::Question),
        ("blocked", NotificationKind::Blocked),
        ("failed", NotificationKind::Failed),
        ("published", NotificationKind::Published),
        ("info", NotificationKind::Info),
        ("warning", NotificationKind::Warning),
        ("error", NotificationKind::Error),
    ] {
        let value = serde_json::to_value(&kind).unwrap();
        assert_eq!(value, json!(label));
        assert_eq!(
            serde_json::from_value::<NotificationKind>(value).unwrap(),
            kind
        );
    }
    // An unknown kind is preserved as the stored string; it never becomes a known kind,
    // so no reader can mistake it for a successful completion.
    let unknown = serde_json::from_value::<NotificationKind>(json!("some-future-kind")).unwrap();
    assert_ne!(unknown, NotificationKind::Completed);
    assert_eq!(
        serde_json::to_value(&unknown).unwrap(),
        json!("some-future-kind")
    );
    assert_eq!(
        serde_json::from_value::<NotificationKind>(json!("some-future-kind")).unwrap(),
        unknown
    );
}

#[test]
fn stored_unknown_kind_is_not_reported_as_completed() {
    let state = State::new();
    let api = open(&state, "sqlite");
    let c = &api.controller;
    c.notifications
        .append(NotificationKind::Info, "Known", "body", None, None)
        .unwrap();
    {
        let conn = rusqlite::Connection::open(state.0.join("notifications.db")).unwrap();
        conn.execute(
            "INSERT INTO notifications (id, at, kind, title, body, card_id, session_id, read)
             VALUES ('note-unknown', '2020-01-01T00:00:00+00:00', 'some-future-kind', 'T', 'B', NULL, NULL, 0)",
            [],
        )
        .unwrap();
    }
    let stored = c.notifications.list(false).unwrap();
    let unknown = stored
        .iter()
        .find(|n| n.id == "note-unknown")
        .expect("the stored row reads back");
    assert_ne!(unknown.kind, NotificationKind::Completed);
    // The API reports the stored string, not a rewritten success kind.
    let (status, body) = api.handle("GET", "/api/notifications", "");
    assert_eq!(status, 200, "{body}");
    let rows: Vec<Value> = serde_json::from_str(&body).unwrap();
    let row = rows
        .iter()
        .find(|n| n["id"] == "note-unknown")
        .expect("the stored row is listed");
    assert_eq!(row["kind"], json!("some-future-kind"));
}

#[test]
fn inbox_pages_cover_history_once_and_count_unread_exactly() {
    let state = State::new();
    let api = open(&state, "sqlite");
    let c = &api.controller;
    let mut ids = vec![];
    for i in 0..6 {
        let n = c
            .notifications
            .append(
                NotificationKind::Info,
                &format!("Note {i}"),
                "body",
                None,
                None,
            )
            .unwrap();
        ids.push(n.id);
    }
    c.notifications.mark_read(&ids[0]).unwrap();

    // The exact unread count comes from the controller without downloading rows.
    let (status, body) = api.handle("GET", "/api/notifications?unread=1&count=1", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["count"], 5);
    // A count is not a list, and a list request never changes the count.
    let (status, body) = api.handle("GET", "/api/notifications?count=1", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["count"], 6);

    // Equal timestamps: force every row to one instant.
    {
        let conn = rusqlite::Connection::open(state.0.join("notifications.db")).unwrap();
        conn.execute(
            "UPDATE notifications SET at='2020-06-01T00:00:00+00:00'",
            [],
        )
        .unwrap();
    }
    // Walk the whole inbox with an exclusive (at,id) continuation. A newer
    // arrival and a read mark land between page one and the rest: the walk must
    // not repeat or skip a row.
    let mut seen: Vec<String> = vec![];
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let url = match &cursor {
            Some(c) => format!("/api/notifications?limit=2&cursor={c}"),
            None => "/api/notifications?limit=2".to_string(),
        };
        let (status, body) = api.handle("GET", &url, "");
        assert_eq!(status, 200, "{body}");
        let page: Vec<Value> = serde_json::from_str(&body).unwrap();
        assert!(page.len() <= 2, "a page exceeded its limit");
        if page.is_empty() {
            break;
        }
        seen.extend(page.iter().map(|n| n["id"].as_str().unwrap().to_string()));
        let last = page.last().unwrap();
        cursor = Some(format!(
            "{}|{}",
            last["at"].as_str().unwrap(),
            last["id"].as_str().unwrap()
        ));
        pages += 1;
        if pages == 1 {
            c.notifications
                .append(NotificationKind::Info, "Arrival", "body", None, None)
                .unwrap();
            c.notifications.mark_read(&ids[1]).unwrap();
        }
        assert!(pages < 20, "paging never finished");
    }
    // The walk is a total order: newest first, equal instants by id descending.
    // Every pre-existing row appears exactly once; the arrival is newer than the
    // cursor, so it never enters an older page and cannot duplicate a row.
    let mut expected = ids.clone();
    expected.sort_by(|a, b| b.cmp(a));
    assert_eq!(
        seen, expected,
        "cursor paging repeated, skipped or invented rows"
    );

    // Unread filter: ids[0] and ids[1] are read. ids[2] is marked read between
    // pages, so it drops out; every other unread row still appears exactly once.
    c.notifications.mark_read(&ids[2]).unwrap();
    let mut unread_seen: Vec<String> = vec![];
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let url = match &cursor {
            Some(c) => format!("/api/notifications?unread=1&limit=2&cursor={c}"),
            None => "/api/notifications?unread=1&limit=2".to_string(),
        };
        let (status, body) = api.handle("GET", &url, "");
        assert_eq!(status, 200, "{body}");
        let page: Vec<Value> = serde_json::from_str(&body).unwrap();
        assert!(page.len() <= 2, "a page exceeded its limit");
        if page.is_empty() {
            break;
        }
        unread_seen.extend(page.iter().map(|n| n["id"].as_str().unwrap().to_string()));
        let last = page.last().unwrap();
        cursor = Some(format!(
            "{}|{}",
            last["at"].as_str().unwrap(),
            last["id"].as_str().unwrap()
        ));
        pages += 1;
        assert!(pages < 20, "unread paging never finished");
    }
    let arrival = c
        .notifications
        .list(true)
        .unwrap()
        .iter()
        .find(|n| n.title == "Arrival")
        .expect("the arrival stays unread")
        .id
        .clone();
    let mut unique = unread_seen.clone();
    unique.sort();
    let before = unique.len();
    unique.dedup();
    assert_eq!(unique.len(), before, "the unread walk repeated a row");
    let mut expected_unread: Vec<String> = ids
        .iter()
        .filter(|id| **id != ids[0] && **id != ids[1] && **id != ids[2])
        .cloned()
        .collect();
    expected_unread.push(arrival);
    expected_unread.sort();
    let mut got = unread_seen.clone();
    got.sort();
    assert_eq!(
        got, expected_unread,
        "marking one row read skipped or kept the wrong unread rows"
    );

    // The delivery path keeps its oldest-first order and never loses history
    // (six seeded rows plus the arrival added mid-walk).
    let all = c.notifications.list(false).unwrap();
    assert_eq!(all.len(), 7, "history was deleted");
    assert!(
        all.windows(2).all(|w| w[0].at <= w[1].at),
        "delivery order broken"
    );

    // A bounded page size is enforced, and a bad limit or cursor is refused.
    let (status, body) = api.handle("GET", "/api/notifications?limit=0", "");
    assert_eq!(status, 400, "{body}");
    let (status, body) = api.handle("GET", "/api/notifications?limit=abc", "");
    assert_eq!(status, 400, "{body}");
    let (status, body) = api.handle("GET", "/api/notifications?cursor=garbage", "");
    assert_eq!(status, 400, "{body}");
    let (status, body) = api.handle("GET", "/api/notifications?limit=2", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[test]
fn embedded_inbox_pages_and_counts() {
    let state = State::new();
    let api = open(&state, "surreal-embedded");
    let c = &api.controller;
    let mut ids = vec![];
    for i in 0..5 {
        let n = c
            .notifications
            .append(
                NotificationKind::Info,
                &format!("Note {i}"),
                "body",
                None,
                None,
            )
            .unwrap();
        ids.push(n.id);
    }
    c.notifications.mark_read(&ids[0]).unwrap();
    let (status, body) = api.handle("GET", "/api/notifications?unread=1&count=1", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["count"], 4);
    let mut seen: Vec<(String, chrono::DateTime<chrono::Utc>)> = vec![];
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let url = match &cursor {
            Some(c) => format!("/api/notifications?limit=2&cursor={c}"),
            None => "/api/notifications?limit=2".to_string(),
        };
        let (status, body) = api.handle("GET", &url, "");
        assert_eq!(status, 200, "{body}");
        let page: Vec<Value> = serde_json::from_str(&body).unwrap();
        assert!(page.len() <= 2);
        if page.is_empty() {
            break;
        }
        seen.extend(page.iter().map(|n| {
            (
                n["id"].as_str().unwrap().to_string(),
                chrono::DateTime::parse_from_rfc3339(n["at"].as_str().unwrap())
                    .unwrap()
                    .with_timezone(&chrono::Utc),
            )
        }));
        let last = page.last().unwrap();
        cursor = Some(format!(
            "{}|{}",
            last["at"].as_str().unwrap(),
            last["id"].as_str().unwrap()
        ));
        pages += 1;
        assert!(pages < 20, "paging never finished");
    }
    // Every row exactly once, newest first, and equal timestamps fall back to id order.
    let mut seen_ids: Vec<String> = seen.iter().map(|(id, _)| id.clone()).collect();
    let mut expected_ids = ids.clone();
    expected_ids.sort();
    let mut unique = seen_ids.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        seen_ids.len(),
        unique.len(),
        "a row was duplicated across pages"
    );
    assert_eq!(seen_ids.len(), expected_ids.len(), "a row was skipped");
    let mut sorted = seen_ids.clone();
    sorted.sort();
    assert_eq!(sorted, expected_ids, "a row was invented");
    for window in seen.windows(2) {
        assert!(window[0].1 >= window[1].1, "pages are not newest first");
        if window[0].1 == window[1].1 {
            assert!(
                window[0].0 > window[1].0,
                "equal timestamps are not ordered by id"
            );
        }
    }
    assert_eq!(
        c.notifications.list(false).unwrap().len(),
        5,
        "history was deleted"
    );
}
