//! Queued and waiting forge events follow the present settings and lookups.

use chrono::{DateTime, TimeDelta, Utc};
use harness::{
    board::CardStatus,
    controller::Controller,
    forge::ForgeError,
    forge_feed::{EventKind, FeedForge, Item, Observation, RemoteEvent},
    forge_store::{link_payload, ForgeLinkKind},
    gitlab::{GitLab, GitLabEndpoints},
    server::Api,
    sessions::InjectionState,
};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use tiny_http::{Response, Server, StatusCode};

#[derive(Default)]
struct State {
    events: Vec<RemoteEvent>,
    /// Present answer of the access lookup; `None` fails it.
    access: Option<bool>,
    asked: usize,
}

#[derive(Default)]
struct Mock(Mutex<State>);

impl FeedForge for Mock {
    fn poll(&self, _: &Item, _: DateTime<Utc>) -> Result<Observation, ForgeError> {
        Ok(Observation {
            identity: "entropy-publisher".into(),
            events: self.0.lock().unwrap().events.clone(),
            state: None,
            incomplete: false,
        })
    }

    fn people(&self, _: &Item) -> Result<Vec<String>, ForgeError> {
        Ok(vec![])
    }

    fn validate_user(&self, _: &Item, name: &str) -> Result<String, ForgeError> {
        Ok(name.into())
    }

    fn write_access(&self, _: &Item, _: &str) -> Result<Option<bool>, ForgeError> {
        let mut state = self.0.lock().unwrap();
        state.asked += 1;
        match state.access {
            Some(write) => Ok(Some(write)),
            None => Err(ForgeError::Read("unavailable".into())),
        }
    }
}

struct Fixture {
    dir: PathBuf,
    api: Api,
    project: String,
    card: String,
    session: Option<String>,
}

impl Fixture {
    fn new(reader: Arc<dyn FeedForge>, link: (&str, &str), running: bool) -> Self {
        let dir = Controller::scratch("forge-queued");
        let api = Api::new(Arc::new(
            Controller::open_fixture(&dir, 2)
                .unwrap()
                .with_feed_forge(reader),
        ));
        let controller = &api.controller;
        let project = controller.board.create_project("queued").unwrap().id;
        let card = controller
            .board
            .create_card(&project, "Change", "Do the work", 1, &[])
            .unwrap()
            .id;
        controller
            .forge
            .link(&link_payload(
                &card,
                &project,
                ForgeLinkKind::MergeRequest,
                link.0,
                &json!({"iid":7,"title":"Change","state":"opened","web_url":link.1}),
            ))
            .unwrap();
        controller.board.ready(&card).unwrap();
        controller.board.mark_running(&card).unwrap();
        let session = if running {
            let session = controller
                .sessions
                .create("agent", &project, "goal")
                .unwrap();
            controller.sessions.link_card(&card, &session.id).unwrap();
            Some(session.id)
        } else {
            controller.board.request_review(&card).unwrap();
            controller.board.mark_done(&card).unwrap();
            None
        };
        Self {
            dir,
            api,
            project,
            card,
            session,
        }
    }

    fn mock(running: bool) -> (Self, Arc<Mock>) {
        let mock = Arc::new(Mock::default());
        let link = (
            "github.com/example/project",
            "https://github.com/example/project/pull/7",
        );
        (Self::new(mock.clone(), link, running), mock)
    }

    fn sweep(&self, minutes: i64) {
        self.api
            .controller
            .sweep_forge_feed(Utc::now() + TimeDelta::minutes(minutes))
            .unwrap();
    }

    fn settings(&self, enabled: bool, mode: &str, people: &[&str]) {
        let people: Vec<Value> = people
            .iter()
            .map(|name| json!({"host":"github.com","username":name}))
            .collect();
        let body = json!({"enabled":enabled,"interval_seconds":60,"mode":mode,"people":people});
        let path = format!("/api/projects/{}/forge/activity", self.project);
        let (status, reply) = self
            .api
            .handle_with_auth("PUT", &path, &body.to_string(), None);
        assert_eq!(status, 200, "{reply}");
    }

    fn states(&self) -> Vec<InjectionState> {
        let session = self.session.as_ref().unwrap();
        let rows = self.api.controller.sessions.injections(session).unwrap();
        rows.into_iter().map(|row| row.state).collect()
    }

    /// Give the next queued entry to the model.
    fn take(&self) -> Option<String> {
        let session = self.session.as_ref().unwrap();
        let taken = self.api.controller.sessions.take_injection(session);
        taken.unwrap().map(|row| row.text)
    }

    fn activity(&self) -> Vec<Value> {
        let path = format!("/api/cards/{}/forge/activity", self.card);
        let (_, body) = self.api.handle("GET", &path, "");
        serde_json::from_str(&body).unwrap()
    }

    fn refused(&self) -> bool {
        self.activity()[0]["not_on_allowlist"].as_bool().unwrap()
    }

    fn notes(&self) -> usize {
        let (_, body) = self.api.handle("GET", "/api/notifications", "");
        serde_json::from_str::<Value>(&body)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["title"].as_str().unwrap().starts_with("Forge: "))
            .count()
    }

    fn done(self) {
        let dir = self.dir.clone();
        drop(self);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

fn push(mock: &Mock, kind: EventKind, write: bool, access_pending: Option<&str>) {
    mock.0.lock().unwrap().events.push(RemoteEvent {
        id: "c1".into(),
        kind,
        author: Some("helper".into()),
        bot: false,
        write_access: Some(write),
        access_pending: access_pending.map(str::to_owned),
        url: "https://github.com/example/project/pull/7#c1".into(),
        text: "Guide the run".into(),
        at: Utc::now() + TimeDelta::seconds(1),
    });
}

#[test]
fn a_narrower_setting_takes_back_a_queued_entry() {
    for (before, people, enabled, after) in [
        ("anyone", &[][..], true, "collaborators"),
        ("listed", &["helper"][..], true, "listed"),
        ("anyone", &[][..], false, "anyone"),
    ] {
        let (f, mock) = Fixture::mock(true);
        f.settings(true, before, people);
        push(&mock, EventKind::Comment, false, None);
        f.sweep(0);
        assert_eq!(f.states(), [InjectionState::Pending], "{after}");
        f.settings(enabled, after, &[]);
        assert_eq!(f.take(), None, "{after}");
        assert_eq!(f.states(), [InjectionState::Rejected], "{after}");
        assert!(f.refused());
        assert_eq!(f.notes(), 1);
        // A wider setting and another poll do not bring it back.
        f.settings(true, "anyone", &[]);
        f.sweep(3);
        assert_eq!(f.take(), None);
        assert_eq!(f.notes(), 1);
        f.done();
    }
}

#[test]
fn an_entry_that_the_model_has_is_not_taken_back() {
    let (f, mock) = Fixture::mock(true);
    f.settings(true, "anyone", &[]);
    push(&mock, EventKind::Comment, false, None);
    f.sweep(0);
    assert!(f.take().is_some());
    f.settings(true, "collaborators", &[]);
    f.sweep(10);
    assert_eq!(f.states(), [InjectionState::Delivered]);
    assert!(!f.refused());
    assert_eq!(f.notes(), 0);
    f.done();
}

#[test]
fn removed_access_takes_back_a_queued_entry() {
    let (f, mock) = Fixture::mock(true);
    push(&mock, EventKind::Comment, true, None);
    f.sweep(0);
    mock.0.lock().unwrap().access = Some(false);
    f.sweep(6);
    assert_eq!(f.states(), [InjectionState::Rejected]);
    assert!(f.refused());
    assert_eq!(f.notes(), 1);
    f.done();
}

#[test]
fn a_queued_entry_with_unknown_access_does_not_reach_the_model() {
    let (f, mock) = Fixture::mock(true);
    push(&mock, EventKind::Comment, true, None);
    f.sweep(0);
    // The second access check gets no answer. The entry waits in the queue.
    f.sweep(6);
    assert_eq!(f.states(), [InjectionState::Pending]);
    assert_eq!(f.take(), None);
    assert_eq!(f.states(), [InjectionState::Rejected]);
    assert!(f.refused());
    assert_eq!(f.notes(), 1);
    f.done();
}

#[test]
fn a_narrower_setting_refuses_unread_rework_text() {
    let (f, mock) = Fixture::mock(false);
    f.settings(true, "anyone", &[]);
    push(&mock, EventKind::ChangesRequested, false, None);
    f.sweep(0);
    let status = f.api.controller.board.card(&f.card).unwrap().status;
    assert_eq!(status, CardStatus::Ready);
    f.settings(true, "collaborators", &[]);
    assert!(f.refused());
    assert_eq!(f.notes(), 1);
    f.done();
}

#[test]
fn a_waiting_event_notifies_when_the_feed_is_off() {
    let (f, mock) = Fixture::mock(true);
    push(&mock, EventKind::Comment, false, Some("helper"));
    f.sweep(0);
    assert_eq!(f.notes(), 0);
    f.settings(false, "collaborators", &[]);
    f.sweep(3);
    assert_eq!(f.notes(), 1);
    assert!(f.refused());
    assert_eq!(mock.0.lock().unwrap().asked, 0);
    mock.0.lock().unwrap().access = Some(true);
    f.settings(true, "collaborators", &[]);
    f.sweep(10);
    f.sweep(20);
    assert_eq!(f.states(), []);
    assert_eq!(f.notes(), 1);
    f.done();
}

const NOT_A_MEMBER: u16 = 299;

/// One merge request with a comment of user 1. `users` is the status of the
/// account lookup and `bot` its answer. `members` is the status of the member
/// lookup, or `NOT_A_MEMBER`.
fn gitlab(users: Arc<AtomicU16>, bot: Arc<AtomicU16>, members: Arc<AtomicU16>) -> Arc<GitLab> {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let at = (Utc::now() + TimeDelta::seconds(30)).to_rfc3339();
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            let url = request.url().to_owned();
            let path = url.split('?').next().unwrap();
            let user = json!({"id": 1, "username": "helper",
                "bot": bot.load(Ordering::SeqCst) == 1});
            let mut code = 200;
            let body: Value = match path {
                "/api/v4/user" => json!({"username": "entropy-bot"}),
                "/api/v4/projects/g%2Fp/merge_requests/7" => json!({
                    "state": "opened", "sha": "a".repeat(40),
                    "source_project_id": 1, "target_project_id": 1,
                }),
                "/api/v4/projects/g%2Fp/merge_requests/7/notes" => json!([
                    {"id": 3, "system": false, "body": "note", "created_at": at,
                        "author": {"id": 1, "username": "helper"}}
                ]),
                "/api/v4/projects/g%2Fp/members/all" => match members.load(Ordering::SeqCst) {
                    200 => json!([{"id": 1, "access_level": 40}]),
                    NOT_A_MEMBER => json!([]),
                    status => {
                        code = status;
                        json!({})
                    }
                },
                "/api/v4/users/1" => {
                    code = users.load(Ordering::SeqCst);
                    if code == 200 {
                        user
                    } else {
                        json!({})
                    }
                }
                "/api/v4/users" => json!([user]),
                _ => json!([]),
            };
            let reply = Response::from_string(body.to_string()).with_status_code(StatusCode(code));
            let _ = request.respond(reply);
        }
    });
    Arc::new(
        GitLab::from_env_with(
            "fixture-token",
            GitLabEndpoints {
                api: format!("{base}/api/v4"),
                web: base,
            },
        )
        .unwrap(),
    )
}

#[test]
fn a_failed_account_lookup_keeps_the_event() {
    for (mode, is_bot) in [("collaborators", 0), ("anyone", 0), ("collaborators", 1)] {
        let users = Arc::new(AtomicU16::new(500));
        let bot = Arc::new(AtomicU16::new(is_bot));
        let link = (
            "gitlab.example/g/p",
            "https://gitlab.example/g/p/-/merge_requests/7",
        );
        let members = Arc::new(AtomicU16::new(200));
        let f = Fixture::new(gitlab(users.clone(), bot, members), link, true);
        if mode == "anyone" {
            f.settings(true, mode, &[]);
        }
        f.sweep(0);
        assert_eq!(f.states(), [], "{mode}");
        assert_eq!(f.activity().len(), 1, "{mode}: the event is visible");
        assert!(f.refused(), "{mode}");
        assert_eq!(f.notes(), 0, "{mode}");
        users.store(200, Ordering::SeqCst);
        f.sweep(3);
        f.sweep(20);
        if is_bot == 1 {
            assert_eq!(f.states(), [], "a bot stays skipped");
            assert_eq!(f.activity().len(), 0);
            assert_eq!(f.notes(), 0);
        } else {
            assert_eq!(f.states(), [InjectionState::Pending], "{mode}");
            assert_eq!(f.notes(), 0, "{mode}");
        }
        f.done();
    }
}

#[test]
fn a_confirmed_person_does_not_undo_a_refusal() {
    // The mode and member lookup at the poll, the mode and member lookup
    // later, and whether the event can then guide the run.
    for (first, member, then, later, delivered) in [
        ("listed", 200, "anyone", 200, false),
        ("listed", 200, "collaborators", 200, false),
        ("collaborators", NOT_A_MEMBER, "anyone", 200, false),
        ("collaborators", 500, "anyone", NOT_A_MEMBER, false),
        ("collaborators", 500, "anyone", 200, true),
        ("anyone", 200, "collaborators", 200, true),
        ("anyone", 500, "collaborators", NOT_A_MEMBER, false),
    ] {
        let case = format!("{first} {member} to {then} {later}");
        let users = Arc::new(AtomicU16::new(500));
        let members = Arc::new(AtomicU16::new(member));
        let link = (
            "gitlab.example/g/p",
            "https://gitlab.example/g/p/-/merge_requests/7",
        );
        let reader = gitlab(users.clone(), Arc::default(), members.clone());
        let f = Fixture::new(reader, link, true);
        f.settings(true, first, &[]);
        f.sweep(0);
        assert_eq!(f.states(), [], "{case}");
        f.settings(true, then, &[]);
        users.store(200, Ordering::SeqCst);
        members.store(later, Ordering::SeqCst);
        f.sweep(3);
        f.sweep(20);
        f.sweep(40);
        if delivered {
            assert_eq!(f.states(), [InjectionState::Pending], "{case}");
            assert_eq!(f.notes(), 0, "{case}");
        } else {
            assert_eq!(f.states(), [], "{case}");
            assert!(f.refused(), "{case}");
            assert_eq!(f.notes(), 1, "{case}");
        }
        f.done();
    }
}
