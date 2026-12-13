//! 6.03: session search semantics are explicit and identical on both backends.
//!
//! The needle is a substring match that folds ASCII case only; `%` matches any
//! run of characters and `_` exactly one. Results page newest first with an
//! exclusive `(updated_at, id)` continuation, and every page holds the same
//! rows on SQLite and embedded SurrealDB. Fixtures are disposable; no
//! external access.

use harness::controller::Controller;
use harness::server::Api;
use serde_json::Value;
use std::sync::Arc;

struct State(std::path::PathBuf);

impl State {
    fn new(tag: &str, backend: &str) -> Self {
        let dir = Controller::scratch(tag);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("storage.toml"), format!("backend = '{backend}'\n")).unwrap();
        Self(dir)
    }
}

fn parsed(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

/// The ids of the search results, in response order.
fn ids(results: &[harness::sessions::Session]) -> Vec<String> {
    results.iter().map(|s| s.id.clone()).collect()
}

fn matrix(state: &State, backend: &str) {
    let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
    let c = &api.controller;
    let (_, body) = api.handle("GET", "/api/health", "");
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["storage"]["backend"], backend);

    let project = c.board.create_project("Search").unwrap();
    let mk = |goal: &str| c.sessions.create("coder", &project.id, goal).unwrap();
    let hundred = mk("100% coverage");
    let coverage = mk("coverage report");
    let underscore = mk("foo_bar target");
    let wild = mk("fooxbar hunt");
    let plain = mk("foobar plain");
    let accent = mk("café résumé");
    let folded = mk("CAFE notes");
    let transcript = mk("a goal without the phrase");
    c.sessions
        .append(&transcript.id, "assistant", "the needle is unique-here")
        .unwrap();

    let search = |needle: &str| c.sessions.search(&project.id, needle).unwrap();
    let set = |needle: &str| {
        let mut v = ids(&search(needle));
        v.sort();
        v
    };

    // "%" is a wildcard for any run of characters, so "cover%" still matches
    // plain substrings and gains nothing; a run that cannot occur matches none.
    let mut expected_cover = vec![hundred.id.clone(), coverage.id.clone()];
    expected_cover.sort();
    assert_eq!(set("cover"), expected_cover);
    assert_eq!(
        set("cover%"),
        set("cover"),
        "a trailing % adds no run to match"
    );
    assert!(set("cover%zzz-never").is_empty());

    // "_" is a wildcard for exactly one character: a literal underscore and
    // any other single character match; a missing character does not.
    let mut expected_foo = vec![underscore.id.clone(), wild.id.clone()];
    expected_foo.sort();
    assert_eq!(
        set("foo_bar"),
        expected_foo,
        "underscore matches one character, including a literal one"
    );
    assert!(
        !set("foo_bar").contains(&plain.id),
        "a missing character does not match"
    );

    // Case folding is ASCII-only and identical on both backends.
    assert_eq!(set("COVER"), set("cover"), "ASCII case folds");
    assert_eq!(
        set("cafe"),
        vec![folded.id.clone()],
        "ASCII needle folds over CAFE"
    );
    assert_eq!(
        set("café"),
        vec![accent.id.clone()],
        "é matches only itself"
    );
    assert!(set("CAFÉ").is_empty(), "non-ASCII case never folds");

    // Transcript text is searched like goals, on both backends.
    assert_eq!(set("unique-here"), vec![transcript.id.clone()]);

    // Paging walks the same ordered rows as the unbounded read, once each.
    let mut batch = Vec::new();
    for n in 0..7 {
        batch.push(mk(&format!("batch item {n}")).id);
    }
    let full = ids(&search("batch"));
    assert_eq!(full.len(), 7);
    let mut walked: Vec<String> = Vec::new();
    let mut cursor = None;
    loop {
        let page = c
            .sessions
            .search_page(
                &project.id,
                "batch",
                Some(harness::sessions::SessionSearchPage {
                    limit: 3,
                    before: cursor.clone(),
                }),
            )
            .unwrap();
        assert!(page.len() <= 3, "a page never exceeds its limit");
        if page.is_empty() {
            break;
        }
        walked.extend(ids(&page));
        let last = page.last().unwrap();
        cursor = Some(harness::sessions::SessionSearchCursor {
            at: last.updated_at,
            id: last.id.clone(),
        });
        assert!(walked.len() <= 9, "paging must terminate");
    }
    assert_eq!(
        walked, full,
        "pages cover every match exactly once, in order"
    );
}

#[test]
fn sqlite_matrix() {
    let state = State::new("m603-sqlite", "sqlite");
    matrix(&state, "sqlite");
}

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[test]
fn embedded_matrix() {
    let state = State::new("m603-embedded", "surreal-embedded");
    matrix(&state, "surreal-embedded");
}

/// The HTTP surface keeps the unbounded default and refuses malformed pages.
#[test]
fn search_api_pages_and_validates() {
    let state = State::new("m603-api", "sqlite");
    let api = Api::new(Arc::new(Controller::open_fixture(&state.0, 1).unwrap()));
    let c = &api.controller;
    let project = c.board.create_project("Api").unwrap();
    for n in 0..5 {
        c.sessions
            .create("coder", &project.id, &format!("paged item {n}"))
            .unwrap();
    }
    let base = format!("/api/sessions/search?project={}", project.id);

    let (status, body) = api.handle("GET", &format!("{base}&q=paged"), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        parsed(&body).as_array().unwrap().len(),
        5,
        "no limit keeps the full list"
    );

    let (status, body) = api.handle("GET", &format!("{base}&q=paged&limit=2"), "");
    assert_eq!(status, 200, "{body}");
    let page = parsed(&body).as_array().unwrap().clone();
    assert_eq!(page.len(), 2);
    let last = &page[1];
    let cursor = format!(
        "{}|{}",
        last["updated_at"].as_str().unwrap(),
        last["id"].as_str().unwrap()
    );

    let (status, body) = api.handle(
        "GET",
        &format!("{base}&q=paged&limit=2&cursor={cursor}"),
        "",
    );
    assert_eq!(status, 200, "{body}");
    let next = parsed(&body).as_array().unwrap().clone();
    assert_eq!(next.len(), 2);
    assert!(
        !page.iter().any(|p| p["id"] == next[0]["id"]),
        "the continuation is exclusive"
    );

    for bad in [
        "limit=0",
        "limit=1001",
        "limit=abc",
        "cursor=not-a-cursor",
        "cursor=2026-12-13T00:00:00Z",
    ] {
        let (status, body) = api.handle("GET", &format!("{base}&q=paged&{bad}"), "");
        assert_eq!(status, 400, "{bad} accepted: {body}");
    }
}
