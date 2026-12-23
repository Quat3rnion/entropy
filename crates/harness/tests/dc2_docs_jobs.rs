//! DC2: web fetch jobs and freshness. Loopback servers only; no real
//! network. Covers the full crawl, ETag refresh with 304, crash resume
//! without replay, cancellation, SSRF-denied redirects, oversized responses,
//! politeness, the docs resource ticket and stale labels.

use harness::controller::Controller;
use harness::docs_cache::{
    DocsStore, FetchConfig, JobKind, JobState, SourceKind, VersionOrigin, VersionState,
};
use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tiny_http::{Header, Response, Server, StatusCode};

/// A loopback doc site with per-path control.
struct TestSite {
    port: u16,
    state: Arc<Mutex<State>>,
    requests: Arc<Mutex<Vec<String>>>,
    done: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<()>,
}

struct State {
    pages: HashMap<String, PageSpec>,
}

#[derive(Clone)]
struct PageSpec {
    body: String,
    content_type: String,
    etag: Option<String>,
    redirect: Option<String>,
    delay: Option<Duration>,
}

impl PageSpec {
    fn text(body: &str) -> Self {
        Self {
            body: body.to_string(),
            content_type: "text/plain".to_string(),
            etag: None,
            redirect: None,
            delay: None,
        }
    }
}

impl TestSite {
    fn start(pages: HashMap<String, PageSpec>) -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let port = server
            .server_addr()
            .to_ip()
            .expect("test site listens on TCP")
            .port();
        let state = Arc::new(Mutex::new(State { pages }));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        let thread_state = state.clone();
        let thread_requests = requests.clone();
        let thread_done = done.clone();
        let handle = std::thread::Builder::new()
            .name("dc2-test-site".into())
            .spawn(move || {
                while !thread_done.load(Ordering::Relaxed) {
                    let request = match server.recv_timeout(Duration::from_millis(100)) {
                        Ok(Some(request)) => request,
                        Ok(None) => continue,
                        Err(_) => continue,
                    };
                    let path = request.url().to_string();
                    let (clean, query) = match path.split_once('?') {
                        Some((clean, query)) => (clean.to_string(), format!("?{query}")),
                        None => (path.clone(), String::new()),
                    };
                    thread_requests.lock().unwrap().push(clean.clone());
                    let spec = thread_state.lock().unwrap().pages.get(&clean).cloned();
                    let response = match spec {
                        None => Response::from_string("not found".to_string())
                            .with_status_code(StatusCode(404)),
                        Some(spec) => {
                            if let Some(delay) = spec.delay {
                                std::thread::sleep(delay);
                            }
                            if let Some(target) = spec.redirect {
                                Response::from_string(String::new())
                                    .with_status_code(StatusCode(302))
                                    .with_header(
                                        Header::from_bytes("Location", target.as_str()).unwrap(),
                                    )
                            } else {
                                let conditional = request.headers().iter().find_map(|header| {
                                    header
                                        .field
                                        .equiv("if-none-match")
                                        .then(|| header.value.as_str().to_string())
                                });
                                let unchanged = spec
                                    .etag
                                    .as_deref()
                                    .zip(conditional)
                                    .is_some_and(|(etag, sent)| sent.trim_matches('"') == etag);
                                if unchanged {
                                    Response::from_string(String::new())
                                        .with_status_code(StatusCode(304))
                                } else {
                                    let mut response = Response::from_string(spec.body.clone())
                                        .with_header(
                                            Header::from_bytes(
                                                "Content-Type",
                                                spec.content_type.as_str(),
                                            )
                                            .unwrap(),
                                        );
                                    if let Some(etag) = &spec.etag {
                                        response = response.with_header(
                                            Header::from_bytes(
                                                "ETag",
                                                format!("\"{etag}\"").as_str(),
                                            )
                                            .unwrap(),
                                        );
                                    }
                                    response
                                }
                            }
                        }
                    };
                    let _ = request.respond(response);
                    let _ = query;
                }
            })
            .unwrap();
        Self {
            port,
            state,
            requests,
            done,
            handle,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }

    fn requests_for(&self, path: &str) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.as_str() == path)
            .count()
    }

    fn replace(&self, path: &str, spec: PageSpec) {
        self.state
            .lock()
            .unwrap()
            .pages
            .insert(path.to_string(), spec);
    }

    fn stop(self) {
        self.done.store(true, Ordering::Relaxed);
        let _ = self.handle.join();
    }
}

fn controller_for(name: &str) -> Controller {
    Controller::open_fixture(&Controller::scratch(name), 1).unwrap()
}

fn config(site: &TestSite) -> FetchConfig {
    FetchConfig {
        allowlist: vec![format!("127.0.0.1:{}", site.port)],
        controller_address: None,
        // Tests stay fast; the politeness test overrides this below.
        politeness_ms: Some(0),
    }
}

fn context(docs: Arc<DocsStore>) -> ToolContext<'static> {
    let root = harness::types::scratch_root();
    ToolContext {
        root: root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(root)),
        card_id: "dc2-docs".to_string(),
        owner: "test".to_string(),
        services: ToolServices {
            docs: Some(docs),
            ..ToolServices::default()
        },
        board: None,
        journal: None,
    }
}

fn run_jobs(controller: &Controller, config: &FetchConfig) -> Result<(), String> {
    let context = harness::docs_cache::JobContext {
        store: &controller.docs,
        effects: &controller.effects,
        resources: controller.resources.clone(),
        config: config.clone(),
        // DC2 tests never configure a provider, so the embeddings phase
        // never needs the usage or secret stores.
        usage: None,
        secrets: None,
    };
    context.run_pending()?;
    Ok(())
}

#[test]
fn a_website_source_crawls_llms_txt_first_and_stays_in_scope() {
    let controller = controller_for("dc2-crawl");
    let mut pages = HashMap::new();
    pages.insert(
        "/docs/llms.txt".to_string(),
        PageSpec::text(
            "# Fixture docs\n\n- [Install guide](/docs/install.md)\n- [Usage](/docs/usage.md)\n- [Outside](/outside.md)\n",
        ),
    );
    pages.insert(
        "/docs/install.md".to_string(),
        PageSpec::text("# Install\n\nRun the fixture installer for offline use.\n"),
    );
    pages.insert(
        "/docs/usage.md".to_string(),
        PageSpec::text("# Usage\n\nThe fixture usage guide explains the commands.\n"),
    );
    pages.insert(
        "/outside.md".to_string(),
        PageSpec::text("# Outside\n\nOut of scope.\n"),
    );
    let site = TestSite::start(pages);
    let library = controller
        .docs
        .add_library("fixture-site", SourceKind::Website, &site.url("/docs/"))
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    run_jobs(&controller, &config(&site)).unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Done, "job failed: {:?}", job.error);
    assert_eq!(job.pages_done, 3, "entry point plus two pages");
    // The in-scope pages are searchable from the local cache.
    let hits = controller.docs.search("installer", None, None, 10).unwrap();
    assert!(hits
        .iter()
        .any(|hit| hit.page_uri.ends_with("/docs/install.md")));
    // The out-of-scope link was noted but never fetched.
    assert_eq!(site.requests_for("/outside.md"), 0);
    site.stop();
}

#[test]
fn the_crawl_stops_at_the_depth_limit() {
    let controller = controller_for("dc2-depth");
    let mut pages = HashMap::new();
    pages.insert(
        "/llms.txt".to_string(),
        PageSpec::text("- [one](/one.md)\n"),
    );
    pages.insert(
        "/one.md".to_string(),
        PageSpec::text("# One\n\nSee [two](/two.md).\n"),
    );
    pages.insert(
        "/two.md".to_string(),
        PageSpec::text("# Two\n\nSee [three](/three.md).\n"),
    );
    pages.insert(
        "/three.md".to_string(),
        PageSpec::text("# Three\n\nSee [four](/four.md).\n"),
    );
    pages.insert(
        "/four.md".to_string(),
        PageSpec::text("# Four\n\nDepth limit.\n"),
    );
    let site = TestSite::start(pages);
    let library = controller
        .docs
        .add_library("depth-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    // Depth 2 from the entry point: one.md (1), two.md (2) are fetched;
    // three.md would be depth 3 and must not be.
    let context = harness::docs_cache::JobContext {
        store: &controller.docs,
        effects: &controller.effects,
        resources: controller.resources.clone(),
        config: config(&site),
        usage: None,
        secrets: None,
    };
    context.run_pending().unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    assert_eq!(
        site.requests_for("/three.md"),
        0,
        "depth limit not enforced"
    );
    assert!(site.requests_for("/two.md") >= 1);
    site.stop();
}

#[test]
fn a_refresh_sends_conditional_requests_and_keeps_the_body_on_304() {
    let controller = controller_for("dc2-freshness");
    let mut pages = HashMap::new();
    pages.insert(
        "/llms.txt".to_string(),
        PageSpec::text("- [Guide](/guide.md)\n"),
    );
    pages.insert(
        "/guide.md".to_string(),
        PageSpec {
            etag: Some("v1".to_string()),
            ..PageSpec::text("# Guide\n\nThe first revision of the guide.\n")
        },
    );
    let site = TestSite::start(pages);
    let library = controller
        .docs
        .add_library("fresh-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    run_jobs(&controller, &config(&site)).unwrap();
    assert_eq!(
        controller.docs.job(&job.id).unwrap().unwrap().state,
        JobState::Done
    );
    // Refresh with an unchanged server: the body stays, the check is honest.
    let refresh = controller
        .docs
        .create_job(JobKind::Refresh, library.id, None)
        .unwrap();
    run_jobs(&controller, &config(&site)).unwrap();
    let refresh = controller.docs.job(&refresh.id).unwrap().unwrap();
    assert_eq!(refresh.state, JobState::Done, "{:?}", refresh.error);
    let page = controller
        .docs
        .page("fresh-site", "current", &site.url("/guide.md"))
        .unwrap()
        .expect("page stored");
    assert_eq!(
        page.check_state,
        harness::docs_cache::CheckState::NotModified
    );
    assert!(page.body.contains("The first revision"));
    // A changed server with a new ETag replaces the body.
    site.replace(
        "/guide.md",
        PageSpec {
            etag: Some("v2".to_string()),
            ..PageSpec::text("# Guide\n\nThe second revision of the guide.\n")
        },
    );
    let refresh = controller
        .docs
        .create_job(JobKind::Refresh, library.id, None)
        .unwrap();
    run_jobs(&controller, &config(&site)).unwrap();
    assert_eq!(
        controller.docs.job(&refresh.id).unwrap().unwrap().state,
        JobState::Done
    );
    let page = controller
        .docs
        .page("fresh-site", "current", &site.url("/guide.md"))
        .unwrap()
        .expect("page stored");
    assert!(
        page.body.contains("The second revision"),
        "refresh must pick up changes"
    );
    site.stop();
}

#[test]
fn a_refresh_targets_the_requested_version_not_the_first() {
    let controller = controller_for("dc2-refresh-version");
    let mut pages = HashMap::new();
    pages.insert(
        "/llms.txt".to_string(),
        PageSpec::text("- [Guide](/guide.md)\n"),
    );
    pages.insert(
        "/guide.md".to_string(),
        PageSpec::text("# Guide\n\nThe guide text.\n"),
    );
    let site = TestSite::start(pages);
    let library = controller
        .docs
        .add_library("versioned-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    // Two versions exist and the lexicographically first is NOT the one the
    // refresh asks for: the job must refresh the requested version only.
    controller
        .docs
        .ensure_version(
            library.id,
            "1.0.0",
            VersionState::Indexed,
            VersionOrigin::Manual,
        )
        .unwrap();
    let newer = controller
        .docs
        .ensure_version(
            library.id,
            "1.0.1",
            VersionState::Stale,
            VersionOrigin::Manual,
        )
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Refresh, library.id, Some(newer))
        .unwrap();
    run_jobs(&controller, &config(&site)).unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    assert!(
        controller
            .docs
            .page("versioned-site", "1.0.1", &site.url("/guide.md"))
            .unwrap()
            .is_some(),
        "the requested version must be refreshed"
    );
    assert!(
        controller
            .docs
            .page("versioned-site", "1.0.0", &site.url("/guide.md"))
            .unwrap()
            .is_none(),
        "the unrequested version must stay untouched"
    );
    site.stop();
}

#[test]
fn a_crashed_job_resumes_without_replaying_a_completed_fetch() {
    let controller = controller_for("dc2-resume");
    let mut pages = HashMap::new();
    pages.insert(
        "/llms.txt".to_string(),
        PageSpec::text("- [a](/a.md)\n- [b](/b.md)\n"),
    );
    pages.insert(
        "/a.md".to_string(),
        PageSpec::text("# A\n\nFirst page of the fixture.\n"),
    );
    pages.insert(
        "/b.md".to_string(),
        PageSpec::text("# B\n\nSecond page of the fixture.\n"),
    );
    let site = TestSite::start(pages);
    let library = controller
        .docs
        .add_library("resume-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    // Simulate a crash after page A: the job is running with a stale
    // heartbeat, page A is stored, and its effect key is completed.
    let uri_a = site.url("/a.md");
    let version_id = controller
        .docs
        .ensure_version(
            library.id,
            "current",
            harness::docs_cache::VersionState::Fetching,
            harness::docs_cache::VersionOrigin::Manual,
        )
        .unwrap();
    controller
        .docs
        .store_page(
            version_id,
            &uri_a,
            "text/plain",
            "A",
            "# A\n\nFirst page of the fixture.\n",
            None,
            None,
            harness::docs_cache::CheckState::Ok,
        )
        .unwrap();
    let key = harness::docs_cache::page_effect_key(&job.id, &uri_a);
    controller.effects.begin(&key, &job.id).unwrap();
    controller.effects.complete(&key, &uri_a).unwrap();
    controller
        .docs
        .force_job_running_with_stale_heartbeat(&job.id, chrono::Duration::seconds(300))
        .unwrap();
    // Recovery marks the job failed with "worker lost" and re-queues it once.
    let context = harness::docs_cache::JobContext {
        store: &controller.docs,
        effects: &controller.effects,
        resources: controller.resources.clone(),
        config: config(&site),
        usage: None,
        secrets: None,
    };
    let recovered = context.recover_stale().unwrap();
    assert_eq!(recovered, 1);
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(
        job.state,
        JobState::Queued,
        "the job must be re-queued once"
    );
    // The resumed run must not fetch page A again.
    context.run_pending().unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    assert_eq!(
        site.requests_for("/a.md"),
        0,
        "a completed fetch must not replay"
    );
    assert!(site.requests_for("/b.md") >= 1);
    site.stop();
}

#[test]
fn a_canceled_job_stops_between_pages() {
    let controller = controller_for("dc2-cancel");
    let mut pages = HashMap::new();
    pages.insert(
        "/llms.txt".to_string(),
        PageSpec::text("- [a](/a.md)\n- [b](/b.md)\n- [c](/c.md)\n"),
    );
    pages.insert("/a.md".to_string(), PageSpec::text("# A\n\nPage one.\n"));
    pages.insert("/b.md".to_string(), PageSpec::text("# B\n\nPage two.\n"));
    pages.insert("/c.md".to_string(), PageSpec::text("# C\n\nPage three.\n"));
    let site = TestSite::start(pages);
    let library = controller
        .docs
        .add_library("cancel-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    let context = harness::docs_cache::JobContext {
        store: &controller.docs,
        effects: &controller.effects,
        resources: controller.resources.clone(),
        config: config(&site),
        usage: None,
        secrets: None,
    };
    // Cancel once the first stored page is done: the worker finishes the
    // current page, then stops between pages.
    let job_id = job.id.clone();
    let store = controller.docs.clone();
    let mut hook = move || {
        store.request_job_cancel(&job_id).unwrap();
    };
    context.run_pending_with_hook(&mut hook).unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Canceled, "cancel must be honored");
    assert!(
        site.requests_for("/c.md") == 0,
        "pages after cancel must not be fetched"
    );
    site.stop();
}

#[test]
fn a_redirect_that_leaves_the_source_scope_ends_the_page() {
    let controller = controller_for("dc2-scope");
    let mut pages = HashMap::new();
    pages.insert(
        "/docs/llms.txt".to_string(),
        PageSpec {
            redirect: Some("/elsewhere.md".to_string()),
            ..PageSpec::text("")
        },
    );
    let site = TestSite::start(pages);
    let library = controller
        .docs
        .add_library("scope-site", SourceKind::Website, &site.url("/docs/"))
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    let context = harness::docs_cache::JobContext {
        store: &controller.docs,
        effects: &controller.effects,
        resources: controller.resources.clone(),
        config: config(&site),
        usage: None,
        secrets: None,
    };
    context.run_pending().unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Failed);
    let error = job.error.expect("the job must record the reason");
    assert!(error.to_lowercase().contains("scope"), "{error}");
    site.stop();
}

#[test]
fn the_sweep_allows_hosts_on_a_project_allowlist() {
    let controller = controller_for("dc2-sweep-allowlist");
    let mut pages = HashMap::new();
    pages.insert("/llms.txt".to_string(), PageSpec::text("- [a](/a.md)\n"));
    pages.insert("/a.md".to_string(), PageSpec::text("# A\n\nOne.\n"));
    let site = TestSite::start(pages);
    // A loopback host is non-public: only an allowlisted sweep can reach it.
    let project = controller.board.create_project("Docs egress").unwrap().id;
    let mut settings = controller.board.project_settings(&project).unwrap();
    settings.sandbox.browser_allowlist = vec![format!("127.0.0.1:{}", site.port)];
    controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();
    let library = controller
        .docs
        .add_library("internal-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    // The controller sweep builds its own config; before the fix it used an
    // empty allowlist and the loopback site was denied as non-public.
    controller.sweep_docs_jobs().unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    site.stop();
}

#[test]
fn a_non_public_destination_is_denied() {
    let controller = controller_for("dc2-ssrf");
    let mut pages = HashMap::new();
    pages.insert("/llms.txt".to_string(), PageSpec::text("- [a](/a.md)\n"));
    pages.insert("/a.md".to_string(), PageSpec::text("# A\n\nOne.\n"));
    let site = TestSite::start(pages);
    // "localhost" resolves to a loopback address that is not on the
    // allowlist, so the destination check must deny it.
    let root = format!("http://localhost:{}/", site.port);
    let library = controller
        .docs
        .add_library("ssrf-site", SourceKind::Website, &root)
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    let context = harness::docs_cache::JobContext {
        store: &controller.docs,
        effects: &controller.effects,
        resources: controller.resources.clone(),
        config: config(&site),
        usage: None,
        secrets: None,
    };
    context.run_pending().unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Failed);
    let error = job.error.expect("the job must record the reason");
    assert!(
        error.to_lowercase().contains("non-public") || error.to_lowercase().contains("destination"),
        "{error}"
    );
    site.stop();
}

#[test]
fn an_oversized_response_is_denied() {
    let controller = controller_for("dc2-oversize");
    let mut pages = HashMap::new();
    pages.insert(
        "/big.md".to_string(),
        PageSpec::text(&"x".repeat(6 * 1024 * 1024)),
    );
    pages.insert(
        "/llms.txt".to_string(),
        PageSpec::text("- [big](/big.md)\n"),
    );
    let site = TestSite::start(pages);
    let library = controller
        .docs
        .add_library("big-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    let context = harness::docs_cache::JobContext {
        store: &controller.docs,
        effects: &controller.effects,
        resources: controller.resources.clone(),
        config: config(&site),
        usage: None,
        secrets: None,
    };
    context.run_pending().unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Failed);
    let error = job.error.expect("the job must record the reason");
    assert!(error.contains("5 MB"), "{error}");
    site.stop();
}

#[test]
fn politeness_spaces_requests_to_one_host() {
    let controller = controller_for("dc2-polite");
    let mut pages = HashMap::new();
    pages.insert(
        "/llms.txt".to_string(),
        PageSpec::text("- [a](/a.md)\n- [b](/b.md)\n- [c](/c.md)\n"),
    );
    pages.insert("/a.md".to_string(), PageSpec::text("# A\n\nOne.\n"));
    pages.insert("/b.md".to_string(), PageSpec::text("# B\n\nTwo.\n"));
    pages.insert("/c.md".to_string(), PageSpec::text("# C\n\nThree.\n"));
    let site = TestSite::start(pages);
    let library = controller
        .docs
        .add_library("polite-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    controller
        .docs
        .set_source_politeness(library.id, 250)
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    let context = harness::docs_cache::JobContext {
        store: &controller.docs,
        effects: &controller.effects,
        resources: controller.resources.clone(),
        config: FetchConfig {
            allowlist: vec![format!("127.0.0.1:{}", site.port)],
            controller_address: None,
            // Use the source row's politeness, as production does.
            politeness_ms: None,
        },
        usage: None,
        secrets: None,
    };
    let started = Instant::now();
    context.run_pending().unwrap();
    let elapsed = started.elapsed();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    // Four requests (entry point plus three pages) to one host need at
    // least three 250 ms gaps.
    assert!(
        elapsed >= Duration::from_millis(700),
        "politeness not enforced: {elapsed:?}"
    );
    site.stop();
}

#[test]
fn the_docs_resource_ticket_limits_docs_work() {
    let controller = controller_for("dc2-ticket");
    let mut pages = HashMap::new();
    pages.insert("/llms.txt".to_string(), PageSpec::text("- [a](/a.md)\n"));
    pages.insert("/a.md".to_string(), PageSpec::text("# A\n\nOne page.\n"));
    let site = TestSite::start(pages);
    let library = controller
        .docs
        .add_library("ticket-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    // Take both docs slots like an operator hold would.
    let held = harness::docs_cache::hold_docs_slots(&controller, 2);
    let context = harness::docs_cache::JobContext {
        store: &controller.docs,
        effects: &controller.effects,
        resources: controller.resources.clone(),
        config: config(&site),
        usage: None,
        secrets: None,
    };
    context.run_pending().unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(
        job.state,
        JobState::Queued,
        "a job must not run without a docs slot"
    );
    assert!(
        job.error
            .as_deref()
            .is_some_and(|note| note.contains("docs")),
        "the wait must be stated honestly: {:?}",
        job.error
    );
    drop(held);
    context.run_pending().unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    site.stop();
}

#[test]
fn stale_pages_are_labeled_in_the_library_list() {
    let controller = controller_for("dc2-stale");
    let mut pages = HashMap::new();
    // index.md is the design's third entry point; its links seed the crawl.
    pages.insert(
        "/index.md".to_string(),
        PageSpec::text("# Index\n\n- [Guide](/guide.md)\n"),
    );
    pages.insert(
        "/guide.md".to_string(),
        PageSpec::text("# Guide\n\nAn old guide.\n"),
    );
    let site = TestSite::start(pages);
    let library = controller
        .docs
        .add_library("stale-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    run_jobs(&controller, &config(&site)).unwrap();
    // Age the page past the 30-day limit.
    let version = controller.docs.versions(library.id).unwrap().remove(0);
    let page = controller
        .docs
        .page("stale-site", &version.version, &site.url("/guide.md"))
        .unwrap()
        .unwrap();
    controller
        .docs
        .set_page_fetch_time(page.id, chrono::Utc::now() - chrono::Duration::days(31))
        .unwrap();
    let registry = ToolRegistry::builtins();
    let result = registry
        .call(
            "docs_list",
            &json!({}),
            &context(controller.docs.clone()),
            &ToolEgress {
                policy: NetworkPolicy::Offline,
            },
        )
        .unwrap();
    assert!(result.output.contains("stale"), "{}", result.output);
    assert!(!result.output.contains("fresh"), "{}", result.output);
    site.stop();
}

#[test]
fn docs_add_and_refresh_queue_jobs_and_respect_egress() {
    let controller = controller_for("dc2-tools");
    let registry = ToolRegistry::builtins();
    let ctx = context(controller.docs.clone());
    // Offline denies the network tools.
    let denied = registry.call(
        "docs_add",
        &json!({"name": "offline-site", "source": {"kind": "website", "url": "https://example.invalid/"}}),
        &ctx,
        &ToolEgress { policy: NetworkPolicy::Offline },
    );
    assert!(
        matches!(denied, Err(harness::tools::ToolError::EgressDenied(_))),
        "{denied:?}"
    );
    // Online queues a fetch job and returns the job id.
    let queued = registry
        .call(
            "docs_add",
            &json!({"name": "queued-site", "source": {"kind": "website", "url": "https://example.invalid/"}}),
            &ctx,
            &ToolEgress { policy: NetworkPolicy::Online },
        )
        .unwrap();
    let payload: serde_json::Value =
        serde_json::from_str(queued.output.trim()).unwrap_or(serde_json::Value::Null);
    assert!(
        payload["job"].is_string(),
        "docs_add must return the job id: {}",
        queued.output
    );
    let job_id = payload["job"].as_str().unwrap();
    let job = controller.docs.job(job_id).unwrap().expect("job exists");
    assert_eq!(job.state, JobState::Queued);
    assert!(controller.docs.library_by_name("queued-site").is_some());
    // A duplicate library name is refused honestly.
    let duplicate = registry.call(
        "docs_add",
        &json!({"name": "queued-site", "source": {"kind": "website", "url": "https://example.invalid/"}}),
        &ctx,
        &ToolEgress { policy: NetworkPolicy::Online },
    );
    assert!(
        duplicate.is_err(),
        "a duplicate name must not pass silently"
    );
    // docs_refresh queues a refresh job for an existing library.
    let refreshed = registry
        .call(
            "docs_refresh",
            &json!({"library": "queued-site"}),
            &ctx,
            &ToolEgress {
                policy: NetworkPolicy::Online,
            },
        )
        .unwrap();
    let payload: serde_json::Value =
        serde_json::from_str(refreshed.output.trim()).unwrap_or(serde_json::Value::Null);
    assert!(payload["job"].is_string(), "{}", refreshed.output);
}

#[test]
fn a_restarted_controller_resumes_queued_and_running_jobs() {
    let dir = Controller::scratch("dc2-restart");
    std::fs::create_dir_all(&dir).unwrap();
    let controller = Controller::open_fixture(&dir, 1).unwrap();
    let library = controller
        .docs
        .add_library(
            "restart-site",
            SourceKind::Website,
            "https://example.invalid/",
        )
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    // Drop and reopen the same state: a restart.
    drop(controller);
    let controller = Controller::open_fixture(&dir, 1).unwrap();
    // Recovery re-queues the running job once; here the job is queued and
    // must survive the restart untouched.
    controller.docs.recover_stale_jobs().unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Queued);
}

#[test]
fn a_refresh_follows_the_links_of_an_unchanged_page() {
    let controller = controller_for("dc2-refresh-links");
    let page = |etag: &str, body: &str| PageSpec {
        etag: Some(etag.to_string()),
        ..PageSpec::text(body)
    };
    let mut pages = HashMap::new();
    pages.insert("/".to_string(), page("r1", "See [a](/a.md).\n"));
    pages.insert("/a.md".to_string(), page("a1", "First revision of a.\n"));
    let site = TestSite::start(pages);
    let library = controller
        .docs
        .add_library("linked-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    run_jobs(&controller, &config(&site)).unwrap();
    site.replace("/a.md", page("a2", "Second revision of a.\n"));
    controller
        .docs
        .create_job(JobKind::Refresh, library.id, None)
        .unwrap();
    run_jobs(&controller, &config(&site)).unwrap();
    let stored = controller
        .docs
        .page("linked-site", "current", &site.url("/a.md"))
        .unwrap()
        .expect("page stored");
    assert!(stored.body.contains("Second revision"), "{}", stored.body);
    site.stop();
}
