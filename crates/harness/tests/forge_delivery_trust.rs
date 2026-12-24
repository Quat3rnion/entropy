//! A pending forge event is judged again when it is delivered.

use chrono::{DateTime, TimeDelta, Utc};
use harness::{
    board::CardStatus,
    controller::Controller,
    forge::ForgeError,
    forge_feed::{EventKind, FeedForge, Item, Observation, RemoteEvent},
    forge_store::{link_payload, ForgeLinkKind},
    server::Api,
};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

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

/// A running card whose session does not accept text yet.
struct Fixture {
    dir: PathBuf,
    api: Api,
    project: String,
    card: String,
    mock: Arc<Mock>,
}

impl Fixture {
    fn new() -> Self {
        let dir = Controller::scratch("forge-trust");
        let mock = Arc::new(Mock::default());
        let api = Api::new(Arc::new(
            Controller::open_fixture(&dir, 2)
                .unwrap()
                .with_feed_forge(mock.clone()),
        ));
        let controller = &api.controller;
        let project = controller.board.create_project("trust").unwrap().id;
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
                "github.com/example/project",
                &json!({"iid":17,"title":"Change","state":"opened",
                    "web_url":"https://github.com/example/project/pull/17"}),
            ))
            .unwrap();
        controller.board.ready(&card).unwrap();
        controller.board.mark_running(&card).unwrap();
        Self {
            dir,
            api,
            project,
            card,
            mock,
        }
    }

    fn push(&self, author: &str, write: bool, access_pending: Option<&str>) {
        self.mock.0.lock().unwrap().events.push(RemoteEvent {
            id: "c1".into(),
            kind: EventKind::Comment,
            author: Some(author.into()),
            bot: false,
            write_access: Some(write),
            access_pending: access_pending.map(str::to_owned),
            url: "https://github.com/example/project/pull/17#c1".into(),
            text: "Guide the run".into(),
            at: Utc::now(),
        });
    }

    fn access(&self, access: Option<bool>) {
        self.mock.0.lock().unwrap().access = access;
    }

    fn sweep(&self, time: DateTime<Utc>) {
        self.api.controller.sweep_forge_feed(time).unwrap();
    }

    fn mode(&self, mode: &str, people: &[&str]) {
        let people: Vec<Value> = people
            .iter()
            .map(|name| json!({"host":"github.com","username":name}))
            .collect();
        let body =
            json!({"enabled":true,"interval_seconds":60,"mode":mode,"people":people}).to_string();
        let path = format!("/api/projects/{}/forge/activity", self.project);
        let (status, reply) = self.api.handle_with_auth("PUT", &path, &body, None);
        assert_eq!(status, 200, "{reply}");
    }

    /// Open the queue of the running card and return the queued texts.
    fn open_queue(&self, time: DateTime<Utc>) -> usize {
        let sessions = &self.api.controller.sessions;
        let session = sessions.create("agent", &self.project, "goal").unwrap();
        sessions.link_card(&self.card, &session.id).unwrap();
        self.sweep(time);
        self.sweep(time + TimeDelta::seconds(5));
        sessions.injections(&session.id).unwrap().len()
    }

    fn refused(&self) -> bool {
        let path = format!("/api/cards/{}/forge/activity", self.card);
        let (_, body) = self.api.handle("GET", &path, "");
        serde_json::from_str::<Value>(&body).unwrap()[0]["not_on_allowlist"]
            .as_bool()
            .unwrap()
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
        assert_eq!(
            self.api.controller.board.card(&self.card).unwrap().status,
            CardStatus::Running
        );
        let dir = self.dir.clone();
        drop(self);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_narrower_mode_applies_to_a_pending_event() {
    let f = Fixture::new();
    f.mode("anyone", &[]);
    f.push("stranger", false, None);
    let now = Utc::now();
    f.sweep(now);
    f.mode("collaborators", &[]);
    assert_eq!(f.open_queue(now + TimeDelta::seconds(10)), 0);
    assert!(f.refused());
    assert_eq!(f.notes(), 1);
    f.done();
}

#[test]
fn a_removed_person_cannot_guide_with_a_pending_event() {
    let f = Fixture::new();
    f.mode("listed", &["helper"]);
    f.push("helper", false, None);
    let now = Utc::now();
    f.sweep(now);
    f.mode("listed", &[]);
    assert_eq!(f.open_queue(now + TimeDelta::seconds(10)), 0);
    assert!(f.refused());
    f.done();
}

#[test]
fn removed_access_applies_to_a_pending_event() {
    let f = Fixture::new();
    f.push("helper", true, None);
    let now = Utc::now();
    f.sweep(now);
    f.access(Some(false));
    assert_eq!(f.open_queue(now + TimeDelta::minutes(6)), 0);
    assert!(f.refused());
    assert_eq!(f.notes(), 1);
    f.done();
}

#[test]
fn a_failed_recheck_waits_and_then_delivers_once() {
    let f = Fixture::new();
    f.push("helper", true, None);
    let now = Utc::now();
    f.sweep(now);
    let later = now + TimeDelta::minutes(6);
    f.sweep(later);
    assert_eq!(f.notes(), 0);
    f.access(Some(true));
    assert_eq!(f.open_queue(later + TimeDelta::minutes(3)), 1);
    assert_eq!(f.notes(), 0);
    f.done();
}

#[test]
fn a_wider_mode_does_not_trust_an_event_that_waits_for_access() {
    let f = Fixture::new();
    f.push("helper", false, Some("helper"));
    let now = Utc::now();
    f.sweep(now);
    assert!(f.refused());
    f.mode("anyone", &[]);
    assert_eq!(f.open_queue(now + TimeDelta::seconds(10)), 0);
    f.access(Some(false));
    f.sweep(now + TimeDelta::minutes(3));
    assert!(f.refused());
    assert_eq!(f.notes(), 1);
    f.done();
}

#[test]
fn the_access_lookup_stops_after_its_limit() {
    let f = Fixture::new();
    f.push("helper", false, Some("helper"));
    let now = Utc::now();
    for hour in 0..20 {
        f.sweep(now + TimeDelta::hours(hour));
        f.sweep(now + TimeDelta::hours(hour) + TimeDelta::seconds(5));
    }
    assert_eq!(f.mock.0.lock().unwrap().asked, 8);
    assert!(f.refused());
    assert_eq!(f.notes(), 1);
    f.done();
}
