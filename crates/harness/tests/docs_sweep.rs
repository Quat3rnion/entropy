//! The docs sweep survives lost workers, failing jobs and failing pages.
//! Loopback servers only.

use harness::controller::Controller;
use harness::docs_cache::{FetchConfig, Job, JobContext, JobKind, JobState, SourceKind};
use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tiny_http::{Header, Response, Server, StatusCode};

#[derive(Clone)]
struct Reply {
    status: u16,
    content_type: &'static str,
    location: Option<&'static str>,
    body: &'static str,
}

fn text(body: &'static str) -> Reply {
    Reply {
        status: 200,
        content_type: "text/plain",
        location: None,
        body,
    }
}

fn status(status: u16) -> Reply {
    Reply { status, ..text("") }
}

struct Site {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    done: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Site {
    fn start(pages: Vec<(&'static str, Reply)>) -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let pages: HashMap<_, _> = pages.into_iter().collect();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        let (seen, stop) = (requests.clone(), done.clone());
        let handle = std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let Ok(Some(request)) = server.recv_timeout(Duration::from_millis(50)) else {
                    continue;
                };
                let path = request.url().to_string();
                seen.lock().unwrap().push(path.clone());
                let reply = pages.get(path.as_str()).cloned().unwrap_or(status(404));
                let mut response = Response::from_string(reply.body)
                    .with_status_code(StatusCode(reply.status))
                    .with_header(Header::from_bytes("Content-Type", reply.content_type).unwrap());
                if let Some(location) = reply.location {
                    response.add_header(Header::from_bytes("Location", location).unwrap());
                }
                let _ = request.respond(response);
            }
        });
        Self {
            port,
            requests,
            done,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn requests_for(&self, path: &str) -> usize {
        let requests = self.requests.lock().unwrap();
        requests.iter().filter(|seen| *seen == path).count()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn open(name: &str) -> (Controller, std::path::PathBuf) {
    let dir = Controller::scratch(name);
    std::fs::create_dir_all(&dir).unwrap();
    (Controller::open_fixture(&dir, 1).unwrap(), dir)
}

fn context<'a>(controller: &'a Controller, allowlist: Vec<String>) -> JobContext<'a> {
    JobContext {
        store: &controller.docs,
        effects: &controller.effects,
        resources: controller.resources.clone(),
        config: FetchConfig {
            allowlist,
            controller_address: None,
            politeness_ms: Some(0),
        },
        usage: None,
        secrets: None,
    }
}

fn job(controller: &Controller, id: &str) -> Job {
    controller.docs.job(id).unwrap().unwrap()
}

fn queue(controller: &Controller, name: &str, kind: JobKind, url: &str) -> String {
    let library = controller
        .docs
        .add_library(name, SourceKind::Website, url)
        .unwrap();
    controller
        .docs
        .create_job(kind, library.id, None)
        .unwrap()
        .id
}

fn lose_worker(controller: &Controller, id: &str) {
    controller
        .docs
        .force_job_running_with_stale_heartbeat(id, chrono::Duration::seconds(300))
        .unwrap();
}

/// Make some updates of one job row fail, as a broken row would.
fn break_updates(dir: &Path, id: &str, when: &str) {
    let conn = rusqlite::Connection::open(dir.join("docs/docs.db")).unwrap();
    conn.execute_batch(&format!(
        "CREATE TRIGGER broken BEFORE UPDATE ON jobs WHEN OLD.id = '{id}' AND {when}
         BEGIN SELECT RAISE(ABORT, 'injected'); END;"
    ))
    .unwrap();
}

#[test]
fn a_second_lost_worker_fails_the_job() {
    let (controller, _) = open("docs-second-loss");
    let id = queue(
        &controller,
        "lib",
        JobKind::Fetch,
        "https://example.invalid/",
    );
    lose_worker(&controller, &id);
    assert_eq!(controller.docs.recover_stale_jobs().unwrap(), 1);
    assert_eq!(job(&controller, &id).state, JobState::Queued);
    lose_worker(&controller, &id);
    assert_eq!(controller.docs.recover_stale_jobs().unwrap(), 1);
    let failed = job(&controller, &id);
    assert_eq!(failed.state, JobState::Failed);
    assert_eq!(failed.error.as_deref(), Some("worker lost"));
    assert!(failed.finished_at.is_some());
}

#[test]
fn one_unrecoverable_row_does_not_stop_recovery() {
    let (controller, dir) = open("docs-recovery-row");
    let bad = queue(
        &controller,
        "a",
        JobKind::Fetch,
        "https://a.example.invalid/",
    );
    let good = queue(
        &controller,
        "b",
        JobKind::Fetch,
        "https://b.example.invalid/",
    );
    lose_worker(&controller, &bad);
    lose_worker(&controller, &good);
    break_updates(&dir, &bad, "1");
    assert_eq!(controller.docs.recover_stale_jobs().unwrap(), 1);
    assert_eq!(job(&controller, &good).state, JobState::Queued);
}

#[test]
fn one_job_that_cannot_be_closed_does_not_stop_the_others() {
    let (controller, dir) = open("docs-broken-job");
    // Removal jobs fail without any network work.
    let bad = queue(
        &controller,
        "a",
        JobKind::Remove,
        "https://a.example.invalid/",
    );
    let good = queue(
        &controller,
        "b",
        JobKind::Remove,
        "https://b.example.invalid/",
    );
    break_updates(&dir, &bad, "NEW.state = 'failed'");
    assert!(context(&controller, Vec::new()).run_pending().is_err());
    assert_eq!(job(&controller, &good).state, JobState::Failed);
}

fn crawl(name: &str, site: &Site) -> (Controller, Job) {
    let (controller, _) = open(name);
    let id = queue(&controller, name, JobKind::Fetch, &site.url("/docs/"));
    context(&controller, vec![format!("127.0.0.1:{}", site.port)])
        .run_pending()
        .unwrap();
    let job = job(&controller, &id);
    (controller, job)
}

#[test]
fn failing_pages_are_skipped_and_counted() {
    let site = Site::start(vec![
        (
            "/docs/llms.txt",
            text("- [a](/docs/private)\n- [b](/docs/file.pdf)\n- [c](/docs/gone)\n- [d](/docs/busy)\n- [e](/docs/away)\n- [f](/docs/ok.md)\n"),
        ),
        ("/docs/private", status(401)),
        (
            "/docs/file.pdf",
            Reply {
                content_type: "application/pdf",
                ..text("%PDF")
            },
        ),
        ("/docs/busy", status(429)),
        (
            "/docs/away",
            Reply {
                location: Some("/elsewhere"),
                ..status(302)
            },
        ),
        ("/docs/ok.md", text("# Fine\n\nA page that works.\n")),
    ]);
    let (controller, job) = crawl("docs-skips", &site);
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    let note = job.error.expect("the report names the skipped pages");
    assert!(note.contains("5 page(s) skipped"), "{note}");
    assert_eq!(site.requests_for("/docs/busy"), 1);
    assert_eq!(site.requests_for("/docs/ok.md"), 1);
    let root = harness::types::scratch_root();
    let listing = ToolRegistry::builtins()
        .call(
            "docs_list",
            &serde_json::json!({}),
            &ToolContext {
                root: root.clone(),
                workspace: Arc::new(harness::workspace::Workspace::new(root)),
                card_id: "docs-sweep".to_string(),
                owner: "test".to_string(),
                services: ToolServices {
                    docs: Some(controller.docs.clone()),
                    ..ToolServices::default()
                },
                board: None,
                journal: None,
            },
            &ToolEgress {
                policy: NetworkPolicy::Offline,
            },
        )
        .unwrap();
    assert!(
        listing.output.contains("5 page(s) skipped"),
        "{}",
        listing.output
    );
}

#[test]
fn a_redirected_entry_point_does_not_fail_the_crawl() {
    let site = Site::start(vec![
        (
            "/docs/llms.txt",
            Reply {
                location: Some("/home"),
                ..status(302)
            },
        ),
        ("/docs/", text("# Root\n\nThe root page.\n")),
    ]);
    let (_controller, job) = crawl("docs-entry-redirect", &site);
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
}

#[test]
fn a_failing_root_with_nothing_stored_fails_the_job() {
    let site = Site::start(vec![("/docs/", status(500))]);
    let (_controller, job) = crawl("docs-root-failure", &site);
    assert_eq!(job.state, JobState::Failed);
    let error = job.error.unwrap();
    assert!(error.contains("500"), "{error}");
    assert_eq!(site.requests_for("/docs/"), 1);
}
