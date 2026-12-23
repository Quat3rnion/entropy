//! How a GitLab poll states the write access of each event author.

use chrono::{TimeDelta, Utc};
use harness::forge::ForgeKind;
use harness::forge_feed::{EventKind, FeedForge, Item, RemoteEvent};
use harness::forge_store::ForgeLinkKind;
use harness::gitlab::{GitLab, GitLabEndpoints};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tiny_http::{Response, Server, StatusCode};

const USERS: [(u64, &str, u64); 4] = [
    (1, "developer", 30),
    (2, "reporter", 20),
    (3, "stranger", 0),
    (4, "unreadable", 40),
];

fn serve(source_project: u64) -> (GitLab, Arc<Mutex<Vec<String>>>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let now = Utc::now().to_rfc3339();
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            let url = request.url().to_owned();
            sink.lock().unwrap().push(url.clone());
            let (path, query) = url.split_once('?').unwrap_or((&url, ""));
            let mut status = 200;
            let user = |id: u64| {
                let (_, name, _) = USERS.iter().find(|u| u.0 == id).unwrap();
                json!({"id": id, "username": name})
            };
            let body: Value = match path {
                "/api/v4/user" => json!({"username": "entropy-bot"}),
                "/api/v4/projects/g%2Fp/merge_requests/7" => json!({
                    "state": "opened", "sha": "a".repeat(40),
                    "source_project_id": source_project, "target_project_id": 1,
                    "author": user(3),
                }),
                "/api/v4/projects/g%2Fp/merge_requests/7/notes" => json!((1..=4)
                    .map(|id| json!({"id": id, "system": false, "body": "note",
                        "created_at": now, "author": user(id)}))
                    .collect::<Vec<_>>()),
                "/api/v4/projects/g%2Fp/merge_requests/7/pipelines" => {
                    json!([{"id": 5, "sha": "a".repeat(40)}])
                }
                "/api/v4/projects/g%2Fp/pipelines/5/jobs" => json!([
                    {"id": 9, "status": "failed", "name": "test", "finished_at": now,
                        "user": user(3)}
                ]),
                "/api/v4/projects/g%2Fp/members/all" => {
                    let id: u64 = query
                        .split('&')
                        .find_map(|pair| pair.strip_prefix("user_ids="))
                        .unwrap()
                        .parse()
                        .unwrap();
                    let level = USERS.iter().find(|u| u.0 == id).unwrap().2;
                    if id == 4 {
                        status = 500;
                        json!({})
                    } else if level == 0 {
                        json!([])
                    } else {
                        json!([{"id": id, "access_level": level}])
                    }
                }
                path => match path.strip_prefix("/api/v4/users/") {
                    Some(id) => user(id.parse().unwrap()),
                    None => json!([]),
                },
            };
            let reply =
                Response::from_string(body.to_string()).with_status_code(StatusCode(status));
            let _ = request.respond(reply);
        }
    });
    let client = GitLab::from_env_with(
        "fixture-token",
        GitLabEndpoints {
            api: format!("{base}/api/v4"),
            web: base,
        },
    )
    .unwrap();
    (client, seen)
}

fn poll(client: &GitLab) -> Vec<RemoteEvent> {
    let item = Item {
        forge: ForgeKind::GitLab,
        host: "gitlab.example".into(),
        repo: "g/p".into(),
        kind: ForgeLinkKind::MergeRequest,
        number: 7,
    };
    FeedForge::poll(client, &item, Utc::now() - TimeDelta::hours(1))
        .unwrap()
        .events
}

fn access(events: &[RemoteEvent], author: &str) -> Option<bool> {
    events
        .iter()
        .find(|e| e.kind == EventKind::Comment && e.author.as_deref() == Some(author))
        .unwrap()
        .write_access
}

fn check(events: &[RemoteEvent]) -> Option<bool> {
    events
        .iter()
        .find(|e| e.kind == EventKind::CheckFailed)
        .unwrap()
        .write_access
}

#[test]
fn members_from_developer_up_have_write_access_and_answers_are_kept() {
    let (client, seen) = serve(1);
    let events = poll(&client);
    assert_eq!(access(&events, "developer"), Some(true));
    assert_eq!(access(&events, "reporter"), Some(false));
    assert_eq!(access(&events, "stranger"), Some(false));
    // A failed lookup is not trusted, and the event stays.
    assert_eq!(access(&events, "unreadable"), Some(false));
    // A job of a merge request from this project needs no lookup.
    assert_eq!(check(&events), None);
    poll(&client);
    let asked = |id: u64| {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|url| {
                url.contains(&format!("user_ids={id}&")) || url.ends_with(&format!("user_ids={id}"))
            })
            .count()
    };
    assert_eq!(asked(1), 1);
    assert_eq!(asked(3), 1);
    assert_eq!(asked(4), 2, "a failed lookup is not remembered");
}

#[test]
fn a_job_of_an_outside_merge_request_is_marked() {
    let (client, _) = serve(2);
    assert_eq!(check(&poll(&client)), Some(false));
}
