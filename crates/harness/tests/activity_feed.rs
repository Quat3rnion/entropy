//! 3.03 (t_d013910d): bounded project activity reads. A project-scoped event
//! cursor replaces the per-card fan-out: the oldest card's newest event appears
//! exactly once, an idle forward poll reads nothing, and the walk covers every
//! event of the 41-card fixture without duplicates or loss.

use harness::controller::Controller;
use harness::server::Api;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;

fn get(api: &Api, path: &str) -> (u16, Value) {
    let (status, body) = api.handle("GET", path, "");
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

/// A 41-card project fixture, every card non-draft like the view's target set.
/// Card 0 is the oldest and receives the newest event of the whole project,
/// so a newest-first window must contain it.
fn fixture_41_cards() -> (Arc<Controller>, String, Vec<String>) {
    let controller =
        Arc::new(Controller::open_fixture(&Controller::scratch("activity-feed"), 1).unwrap());
    let project = controller.board.create_project("activity").unwrap();
    let mut cards = Vec::new();
    for i in 0..41 {
        let card = controller
            .board
            .create_card(&project.id, &format!("card {i}"), "", 0, &[])
            .unwrap();
        let id = card.id;
        cards.push(id.clone());
        controller.board.ready(&id).unwrap();
        // Give a few mid cards extra history so pages hold multiple events per card.
        if (1..=5).contains(&i) {
            controller.board.inspect(&id).unwrap();
        }
    }
    // The oldest card gets the newest event of the project.
    controller.board.inspect(&cards[0]).unwrap();
    (controller, project.id, cards)
}

#[test]
fn project_events_walk_covers_every_event_exactly_once() {
    let (controller, project, cards) = fixture_41_cards();
    let api = Api::new(controller.clone());
    let all = controller.board.all_events().unwrap();
    let total = all.len() as i64;
    assert!(total >= 41, "fixture must hold events for all 41 cards");
    let newest_wanted = all.last().unwrap().seq;
    assert_eq!(
        all.last().unwrap().card_id,
        cards[0],
        "oldest card holds the newest event"
    );

    // Initial page: newest events, oldest first inside the page, honest coverage.
    let (status, page) = get(&api, &format!("/api/projects/{project}/events?limit=10"));
    assert_eq!(status, 200, "{page}");
    let events = page["events"].as_array().unwrap();
    assert_eq!(events.len(), 10);
    assert_eq!(page["total"], json_total(total));
    assert_eq!(page["has_newer"], false);
    assert_eq!(page["has_older"], true);
    let seqs: Vec<i64> = events.iter().map(|e| e["seq"].as_i64().unwrap()).collect();
    assert!(
        seqs.windows(2).all(|w| w[0] < w[1]),
        "page must be oldest first"
    );
    assert!(
        seqs.contains(&newest_wanted),
        "newest event must be in the first page"
    );

    // Backfill walk with the before cursor: every event exactly once, ending honestly.
    let mut seen: HashSet<i64> = seqs.iter().copied().collect();
    let mut cursor = seqs[0];
    let mut pages = 1;
    loop {
        let (status, page) = get(
            &api,
            &format!("/api/projects/{project}/events?before={cursor}&limit=10"),
        );
        assert_eq!(status, 200, "{page}");
        let events = page["events"].as_array().unwrap();
        assert!(
            events.iter().all(|e| e["seq"].as_i64().unwrap() < cursor),
            "cursor bound leaks"
        );
        assert_eq!(page["total"], json_total(total));
        if events.is_empty() {
            assert_eq!(
                page["has_older"], false,
                "an empty page must not claim older events"
            );
            break;
        }
        for e in events {
            let seq = e["seq"].as_i64().unwrap();
            assert!(seen.insert(seq), "event {seq} shown twice");
        }
        pages += 1;
        cursor = events[0]["seq"].as_i64().unwrap();
        if !page["has_older"].as_bool().unwrap() {
            break;
        }
    }
    assert_eq!(seen.len() as i64, total, "walk missed events");
    assert!(
        pages >= 5,
        "41 cards over 10-event pages must take several pages"
    );
    let oldest_newest = seen.iter().filter(|s| **s == newest_wanted).count();
    assert_eq!(
        oldest_newest, 1,
        "oldest card's newest event appears exactly once"
    );

    // Per-event payload parity with the legacy per-card endpoint.
    let legacy = controller.board.events(&cards[0]).unwrap();
    let (_, page) = get(&api, &format!("/api/projects/{project}/events?limit=1000"));
    for e in page["events"].as_array().unwrap() {
        if e["card_id"] == cards[0] && e["seq"] == newest_wanted {
            assert_eq!(
                *e,
                serde_json::to_value(legacy.last().unwrap()).unwrap(),
                "event shape drifted from the legacy endpoint"
            );
        }
    }
}

fn json_total(n: i64) -> Value {
    Value::from(n)
}

#[test]
fn forward_cursor_reads_nothing_when_idle_and_once_when_new() {
    let (controller, project, cards) = fixture_41_cards();
    let api = Api::new(controller.clone());
    let all = controller.board.all_events().unwrap();
    let newest = all.last().unwrap().seq;

    // Idle: the highest known seq returns an empty page and claims nothing newer.
    let (status, page) = get(
        &api,
        &format!("/api/projects/{project}/events?after={newest}&limit=100"),
    );
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["events"].as_array().unwrap().len(), 0);
    assert_eq!(page["has_newer"], false);

    // One new event: the forward cursor returns exactly it, once.
    controller.board.inspect(&cards[1]).unwrap();
    let added = controller.board.all_events().unwrap().last().unwrap().seq;
    assert!(added > newest);
    let (status, page) = get(
        &api,
        &format!("/api/projects/{project}/events?after={newest}&limit=100"),
    );
    assert_eq!(status, 200, "{page}");
    let events = page["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["seq"], json_total(added));
    assert_eq!(page["has_newer"], false);
    // The next idle poll stays empty.
    let (_, page) = get(
        &api,
        &format!("/api/projects/{project}/events?after={added}&limit=100"),
    );
    assert_eq!(page["events"].as_array().unwrap().len(), 0);
}

#[test]
fn activity_endpoint_bounds_limits_validates_input_and_holds_the_viewer_role() {
    let (controller, project, _cards) = fixture_41_cards();
    let api = Api::new(controller.clone());
    // Unknown project and bad cursors are honest errors, never empty success.
    assert_eq!(get(&api, "/api/projects/prj-missing/events").0, 404);
    assert_eq!(
        get(&api, &format!("/api/projects/{project}/events?after=-1")).0,
        400
    );
    assert_eq!(
        get(&api, &format!("/api/projects/{project}/events?after=x")).0,
        400
    );
    assert_eq!(
        get(&api, &format!("/api/projects/{project}/events?limit=0")).0,
        400
    );
    assert_eq!(
        get(
            &api,
            &format!("/api/projects/{project}/events?limit=100000")
        )
        .0,
        400
    );
    // A huge limit is clamped by the client contract but still served within bounds.
    let (status, page) = get(&api, &format!("/api/projects/{project}/events?limit=1000"));
    assert_eq!(status, 200, "{page}");
    assert!(page["events"].as_array().unwrap().len() <= 1000);

    // Role boundary: the feed is Viewer-level, like the legacy per-card endpoint.
    use harness::auth::Role;
    let owner = controller
        .auth
        .setup_owner("owner", "feed-password")
        .unwrap()
        .unwrap();
    controller
        .auth
        .set_password("viewer", Role::Viewer, "feed-password")
        .unwrap();
    controller.auth.set_required(true).unwrap();
    let viewer = controller
        .auth
        .authenticate("viewer", "feed-password")
        .unwrap()
        .unwrap();
    let path = format!("/api/projects/{project}/events");
    assert_eq!(
        api.handle("GET", &path, "").0,
        401,
        "anonymous must not read the feed"
    );
    let (status, _) = api.handle_with_auth("GET", &path, "", Some(viewer.token.as_str()));
    assert_eq!(status, 200, "viewer must read the feed");
    let (status, _) = api.handle_with_auth("GET", &path, "", Some(owner.token.as_str()));
    assert_eq!(status, 200);
}

#[test]
fn extreme_cursors_do_not_overflow_and_stay_honest() {
    let (controller, project, _cards) = fixture_41_cards();
    let api = Api::new(controller.clone());
    // after = i64::MAX must not compute MAX+1: an empty forward page that claims nothing newer.
    let (status, page) = get(
        &api,
        &format!("/api/projects/{project}/events?after=9223372036854775807&limit=10"),
    );
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["events"].as_array().unwrap().len(), 0);
    assert_eq!(page["has_newer"], false);
    assert_eq!(
        page["has_older"], true,
        "the held history is older than the cursor"
    );
    // before = 0 must not compute -1 by wrapping: an empty backfill page that claims newer history.
    let (status, page) = get(
        &api,
        &format!("/api/projects/{project}/events?before=0&limit=10"),
    );
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["events"].as_array().unwrap().len(), 0);
    assert_eq!(page["has_older"], false);
    assert_eq!(page["has_newer"], true);
    // The largest legal limit still serves within bounds.
    let (status, page) = get(&api, &format!("/api/projects/{project}/events?limit=1000"));
    assert_eq!(status, 200, "{page}");
    assert!(page["events"].as_array().unwrap().len() <= 1000);
}

#[test]
fn legacy_fanout_vs_cursor_costs_on_the_41_card_fixture() {
    let (controller, project, cards) = fixture_41_cards();
    let api = Api::new(controller.clone());
    // Legacy: one request and full history per non-draft card (the old view read
    // the newest 40; 41 cards is the worst case the audit measured).
    let mut legacy_calls = 0;
    let mut legacy_bytes = 0usize;
    for id in &cards {
        let (status, body) = api.handle("GET", &format!("/api/cards/{id}/events"), "");
        assert_eq!(status, 200);
        legacy_calls += 1;
        legacy_bytes += body.len();
    }
    // New: one bounded initial page request, however many cards exist.
    let (status, body) = api.handle(
        "GET",
        &format!("/api/projects/{project}/events?limit=10"),
        "",
    );
    assert_eq!(status, 200);
    println!("legacy: {legacy_calls} calls, {legacy_bytes} bytes");
    println!("cursor: 1 call, {} bytes", body.len());
    assert_eq!(legacy_calls, 41);
    assert!(
        body.len() < legacy_bytes,
        "one bounded page must not exceed the whole fan-out"
    );
}
