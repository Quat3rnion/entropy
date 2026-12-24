//! A failed GitLab member lookup does not decide the trust of an event.

use chrono::{TimeDelta, Utc};
use harness::{
    board::CardStatus,
    controller::Controller,
    forge_store::{link_payload, ForgeLinkKind},
    gitlab::{GitLab, GitLabEndpoints},
    server::Api,
};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use tiny_http::{Response, Server, StatusCode};

/// One merge request with a comment of user 1, and for an outside source also
/// a failed job. `status` is the answer of the member lookup.
fn serve(source_project: u64, status: Arc<AtomicU16>, at: String) -> GitLab {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    std::thread::spawn(move || {
        while let Ok(request) = server.recv() {
            let url = request.url().to_owned();
            let path = url.split('?').next().unwrap();
            let user = json!({"id": 1, "username": "helper"});
            let outside = source_project != 1;
            let mut code = 200;
            let body: Value = match path {
                "/api/v4/user" => json!({"username": "entropy-bot"}),
                "/api/v4/projects/g%2Fp/merge_requests/7" => json!({
                    "state": "opened", "sha": "a".repeat(40),
                    "source_project_id": source_project, "target_project_id": 1,
                    "author": user,
                }),
                "/api/v4/projects/g%2Fp/merge_requests/7/notes" if !outside => json!([
                    {"id": 3, "system": false, "body": "note", "created_at": at, "author": user}
                ]),
                "/api/v4/projects/g%2Fp/merge_requests/7/pipelines" if outside => {
                    json!([{"id": 5, "sha": "a".repeat(40)}])
                }
                "/api/v4/projects/g%2Fp/pipelines/5/jobs" => json!([
                    {"id": 9, "status": "failed", "name": "test", "finished_at": at, "user": user}
                ]),
                "/api/v4/projects/g%2Fp/members/all" => {
                    code = status.load(Ordering::SeqCst);
                    if code == 200 {
                        json!([{"id": 1, "access_level": 40}])
                    } else {
                        json!({})
                    }
                }
                "/api/v4/users/1" => user,
                "/api/v4/users" => json!([user]),
                _ => json!([]),
            };
            let reply = Response::from_string(body.to_string()).with_status_code(StatusCode(code));
            let _ = request.respond(reply);
        }
    });
    GitLab::from_env_with(
        "fixture-token",
        GitLabEndpoints {
            api: format!("{base}/api/v4"),
            web: base,
        },
    )
    .unwrap()
}

struct Fixture {
    dir: PathBuf,
    api: Api,
    card: String,
    session: Option<String>,
    status: Arc<AtomicU16>,
}

impl Fixture {
    fn new(source_project: u64, first_status: u16, running: bool) -> Self {
        let dir = Controller::scratch("gitlab-lookup");
        let status = Arc::new(AtomicU16::new(first_status));
        let at = (Utc::now() + TimeDelta::minutes(10)).to_rfc3339();
        let client = serve(source_project, status.clone(), at);
        let api = Api::new(Arc::new(
            Controller::open_fixture(&dir, 2)
                .unwrap()
                .with_feed_forge(Arc::new(client)),
        ));
        let controller = &api.controller;
        let project = controller.board.create_project("lookup").unwrap().id;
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
                "gitlab.example/g/p",
                &json!({"iid":7,"title":"Change","state":"opened",
                    "web_url":"https://gitlab.example/g/p/-/merge_requests/7"}),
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
            card,
            session,
            status,
        }
    }

    fn sweep(&self, minutes: i64) {
        self.api
            .controller
            .sweep_forge_feed(Utc::now() + TimeDelta::minutes(minutes))
            .unwrap();
    }

    fn queued(&self) -> usize {
        let session = self.session.as_ref().unwrap();
        self.api
            .controller
            .sessions
            .injections(session)
            .unwrap()
            .len()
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

#[test]
fn a_failed_lookup_is_tried_again_and_then_delivers_once() {
    for failure in [500, 403] {
        let f = Fixture::new(1, failure, true);
        f.sweep(0);
        assert_eq!((f.queued(), f.notes()), (0, 0), "{failure}");
        f.status.store(200, Ordering::SeqCst);
        f.sweep(3);
        f.sweep(20);
        assert_eq!((f.queued(), f.notes()), (1, 0), "{failure}");
        f.done();
    }
}

#[test]
fn an_absent_member_is_a_final_answer() {
    let f = Fixture::new(1, 404, true);
    f.sweep(0);
    f.status.store(200, Ordering::SeqCst);
    f.sweep(20);
    assert_eq!((f.queued(), f.notes()), (0, 1));
    f.done();
}

#[test]
fn a_failed_job_of_an_outside_merge_request_waits_for_the_lookup() {
    let f = Fixture::new(2, 500, false);
    let status = |f: &Fixture| f.api.controller.board.card(&f.card).unwrap().status;
    f.sweep(0);
    assert_eq!(status(&f), CardStatus::Done);
    f.status.store(200, Ordering::SeqCst);
    f.sweep(3);
    assert_eq!(status(&f), CardStatus::Ready);
    f.done();
}
