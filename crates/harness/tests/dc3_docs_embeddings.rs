//! DC3: embeddings and hybrid search. A loopback stub speaks the
//! OpenAI-compatible embeddings API with deterministic bag-of-words
//! vectors, so no real network is touched. Covers: hybrid search finding
//! a semantic hit full text misses, honest fts_only without a provider,
//! model change marking vectors stale and queueing a re-embed, usage
//! rows under the capability label, probe failure failing the save,
//! secret-backed keys, and a replayed embedding that never double
//! charges.

use harness::controller::Controller;
use harness::docs_cache::embed::{configure, EmbedInput};
use harness::docs_cache::store::VersionState;
use harness::docs_cache::{DocsStore, FetchConfig, JobKind, JobState, SourceKind};
use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tiny_http::{Header, Response, Server, StatusCode};

const STUB_PROVIDER: &str = "stub-provider";
const STUB_DIM: usize = 32;
/// The usage the stub provider reports: a fixed token count, so a test can
/// prove the provider's real report reaches the usage ledger.
const STUB_USAGE_PROMPT_TOKENS: u64 = 1234;

/// A loopback documentation site serving fixed Markdown pages.
struct DocSite {
    port: u16,
    done: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<()>,
}

impl DocSite {
    fn start(pages: HashMap<String, String>) -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let port = server
            .server_addr()
            .to_ip()
            .expect("test site listens on TCP")
            .port();
        let done = Arc::new(AtomicBool::new(false));
        let thread_done = done.clone();
        let handle = std::thread::Builder::new()
            .name("dc3-doc-site".into())
            .spawn(move || {
                while !thread_done.load(Ordering::Relaxed) {
                    let Ok(Some(request)) = server.recv_timeout(Duration::from_millis(100)) else {
                        continue;
                    };
                    let path = request.url().to_string();
                    let path = path.split('?').next().unwrap_or(&path).to_string();
                    let response = match pages.get(&path) {
                        Some(body) => Response::from_string(body.clone())
                            .with_header(Header::from_bytes("Content-Type", "text/plain").unwrap()),
                        None => Response::from_string("not found".to_string())
                            .with_status_code(StatusCode(404)),
                    };
                    let _ = request.respond(response);
                }
            })
            .unwrap();
        Self { port, done, handle }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }

    fn stop(self) {
        self.done.store(true, Ordering::Relaxed);
        let _ = self.handle.join();
    }
}

/// One request the stub embedding provider saw.
#[derive(Clone, Debug)]
struct StubRequest {
    model: String,
    inputs: usize,
    auth: Option<String>,
}

/// State shared with the stub server thread.
#[derive(Default)]
struct StubState {
    fail: Option<String>,
    expected_auth: Option<String>,
}

/// A loopback OpenAI-compatible embeddings provider. Vectors are a
/// deterministic bag of hashed words with a small synonym map, so
/// semantic hits are predictable without a real model.
struct StubEmbed {
    port: u16,
    state: Arc<Mutex<StubState>>,
    requests: Arc<Mutex<Vec<StubRequest>>>,
    done: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<()>,
}

impl StubEmbed {
    fn start() -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let port = server
            .server_addr()
            .to_ip()
            .expect("stub listens on TCP")
            .port();
        let state = Arc::new(Mutex::new(StubState::default()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        let (thread_state, thread_requests, thread_done) =
            (state.clone(), requests.clone(), done.clone());
        let handle = std::thread::Builder::new()
            .name("dc3-stub-embed".into())
            .spawn(move || {
                while !thread_done.load(Ordering::Relaxed) {
                    let Ok(Some(mut request)) = server.recv_timeout(Duration::from_millis(100))
                    else {
                        continue;
                    };
                    let mut body = String::new();
                    let _ = request.as_reader().read_to_string(&mut body);
                    let state = thread_state.lock().unwrap();
                    let auth = request
                        .headers()
                        .iter()
                        .find(|header| header.field.equiv("authorization"))
                        .map(|header| header.value.as_str().to_string());
                    let reply = if let Some(message) = &state.fail {
                        Response::from_string(
                            json!({"error": {"message": message.clone()}}).to_string(),
                        )
                        .with_status_code(StatusCode(500))
                    } else if let Some(expected) = &state.expected_auth {
                        if auth.as_deref() != Some(expected.as_str()) {
                            Response::from_string(
                                json!({"error": {"message": "missing or wrong API key"}})
                                    .to_string(),
                            )
                            .with_status_code(StatusCode(401))
                        } else {
                            embeddings_reply(&body, &thread_requests, &auth)
                        }
                    } else {
                        embeddings_reply(&body, &thread_requests, &auth)
                    };
                    drop(state);
                    let _ = request.respond(reply);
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

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn fail(&self, message: &str) {
        self.state.lock().unwrap().fail = Some(message.to_string());
    }

    fn recover(&self) {
        self.state.lock().unwrap().fail = None;
    }

    fn require_auth(&self, value: &str) {
        self.state.lock().unwrap().expected_auth = Some(value.to_string());
    }

    fn requests(&self) -> Vec<StubRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn stop(self) {
        self.done.store(true, Ordering::Relaxed);
        let _ = self.handle.join();
    }
}

fn embeddings_reply(
    body: &str,
    requests: &Mutex<Vec<StubRequest>>,
    auth: &Option<String>,
) -> Response<std::io::Cursor<Vec<u8>>> {
    let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let model = parsed["model"].as_str().unwrap_or_default().to_string();
    let inputs: Vec<String> = match parsed["input"].as_array() {
        Some(items) => items
            .iter()
            .map(|item| item.as_str().unwrap_or_default().to_string())
            .collect(),
        None => vec![parsed["input"].as_str().unwrap_or_default().to_string()],
    };
    requests.lock().unwrap().push(StubRequest {
        model: model.clone(),
        inputs: inputs.len(),
        auth: auth.clone(),
    });
    let data: Vec<serde_json::Value> = inputs
        .iter()
        .enumerate()
        .map(|(index, text)| json!({"index": index, "embedding": stub_embedding(text, STUB_DIM)}))
        .collect();
    let reply = json!({
        "data": data,
        "model": model,
        "usage": {
            "prompt_tokens": STUB_USAGE_PROMPT_TOKENS,
            "total_tokens": STUB_USAGE_PROMPT_TOKENS
        }
    });
    Response::from_string(reply.to_string())
        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
}

/// Deterministic bag-of-words vector with a small synonym map and L2
/// normalization.
fn stub_embedding(text: &str, dim: usize) -> Vec<f32> {
    const SYNONYMS: [(&str, &str); 2] = [("feline", "cat"), ("kitty", "cat")];
    let mut vector = vec![0f32; dim];
    for token in text.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
        if token.is_empty() {
            continue;
        }
        let token = SYNONYMS
            .iter()
            .find(|(from, _)| *from == token)
            .map_or(token, |(_, to)| to);
        let hash = fnv1a(token.as_bytes());
        vector[hash as usize % dim] += 1.0;
    }
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm > 0.0 {
        for value in vector.iter_mut() {
            *value /= norm;
        }
    }
    vector
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// The shared fixture: page x repeats the query words, page y is a
/// semantic match without them.
fn fixture_pages() -> HashMap<String, String> {
    let mut pages = HashMap::new();
    pages.insert(
        "/llms.txt".to_string(),
        "- [Feline care](/x.md)\n- [Cat care](/y.md)\n".to_string(),
    );
    pages.insert(
        "/x.md".to_string(),
        "# Feline care\n\nFeline care basics for new owners.\n".to_string(),
    );
    pages.insert(
        "/y.md".to_string(),
        "# Cat care\n\nCat care means feeding and fresh water every day.\n".to_string(),
    );
    pages
}

fn controller_for(name: &str) -> Controller {
    Controller::open_fixture(&Controller::scratch(name), 1).unwrap()
}

fn site_config(site: &DocSite) -> FetchConfig {
    FetchConfig {
        allowlist: vec![format!("127.0.0.1:{}", site.port)],
        controller_address: None,
        politeness_ms: Some(0),
    }
}

fn run_jobs(controller: &Controller, config: &FetchConfig) -> Result<(), String> {
    let context = harness::docs_cache::JobContext {
        store: &controller.docs,
        effects: &controller.effects,
        resources: controller.resources.clone(),
        config: config.clone(),
        usage: Some(controller.usage.as_ref()),
        secrets: Some(controller.secrets.as_ref()),
    };
    context.run_pending()?;
    Ok(())
}

fn context(docs: Arc<DocsStore>) -> ToolContext<'static> {
    let root = harness::types::scratch_root();
    ToolContext {
        root: root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(root)),
        card_id: "dc3-docs".to_string(),
        owner: "test".to_string(),
        services: ToolServices {
            docs: Some(docs),
            ..ToolServices::default()
        },
        board: None,
        journal: None,
    }
}

fn search_tool(controller: &Controller, query: &str) -> String {
    ToolRegistry::builtins()
        .call(
            "docs_search",
            &json!({"query": query}),
            &context(controller.docs.clone()),
            &ToolEgress {
                policy: NetworkPolicy::Online,
            },
        )
        .unwrap()
        .output
}

fn stub_settings(model: &str) -> EmbedInput {
    EmbedInput {
        provider: STUB_PROVIDER.to_string(),
        base_url: String::new(),
        model: model.to_string(),
        api_key: None,
    }
}

fn label(model: &str) -> String {
    format!("capability:embed:{STUB_PROVIDER}/{model}")
}

fn coverage(controller: &Controller, model: &str) -> (u64, u64) {
    controller
        .docs
        .vector_coverage(&label(model), None, None)
        .unwrap()
}

fn usage_rows_with_model(controller: &Controller, model_label: &str) -> Vec<serde_json::Value> {
    let exported: Vec<serde_json::Value> =
        serde_json::from_str(&controller.usage.export_json().unwrap()).unwrap();
    exported
        .into_iter()
        .filter(|row| row["model"].as_str() == Some(model_label))
        .collect()
}

#[test]
fn hybrid_search_finds_a_semantic_hit_that_full_text_misses() {
    // Plain install: no provider, so search is full-text only.
    let plain = controller_for("dc3-plain");
    let plain_site = DocSite::start(fixture_pages());
    let plain_library = plain
        .docs
        .add_library("plain-site", SourceKind::Website, &plain_site.url("/"))
        .unwrap();
    plain
        .docs
        .create_job(JobKind::Fetch, plain_library.id, None)
        .unwrap();
    run_jobs(&plain, &site_config(&plain_site)).unwrap();
    let full_text = search_tool(&plain, "feline care");
    assert!(full_text.contains("mode: fts_only"), "{full_text}");
    assert!(full_text.contains("/x.md"), "{full_text}");
    assert!(
        !full_text.contains("/y.md"),
        "full text must not invent the semantic page: {full_text}"
    );
    plain_site.stop();

    // The same fixture with a configured provider searches in hybrid mode.
    let hybrid = controller_for("dc3-hybrid");
    let stub = StubEmbed::start();
    let mut input = stub_settings("embed-model-a");
    input.base_url = stub.url();
    configure(&hybrid.docs, Some(hybrid.secrets.as_ref()), input).unwrap();
    let site = DocSite::start(fixture_pages());
    let library = hybrid
        .docs
        .add_library("hybrid-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    hybrid
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    run_jobs(&hybrid, &site_config(&site)).unwrap();
    let result = search_tool(&hybrid, "feline care");
    assert!(result.contains("mode: hybrid"), "{result}");
    assert!(
        result.contains("/x.md"),
        "the full-text hit must survive: {result}"
    );
    assert!(
        result.contains("/y.md"),
        "hybrid search must find the semantic hit: {result}"
    );
    site.stop();
    stub.stop();
}

#[test]
fn search_without_a_provider_stays_fts_only_and_honest() {
    let controller = controller_for("dc3-noprovider");
    assert!(controller.docs.embed_settings().unwrap().is_none());
    let site = DocSite::start(fixture_pages());
    let library = controller
        .docs
        .add_library("quiet-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    run_jobs(&controller, &site_config(&site)).unwrap();
    let output = search_tool(&controller, "cat care");
    assert!(output.contains("mode: fts_only"), "{output}");
    assert!(
        output.contains("no embedding provider is configured"),
        "the reason must be stated: {output}"
    );
    assert!(output.contains("/y.md"), "{output}");
    site.stop();
}

#[test]
fn a_model_change_marks_vectors_stale_and_queues_a_reembed() {
    let controller = controller_for("dc3-model-change");
    let stub = StubEmbed::start();
    let mut input = stub_settings("embed-model-a");
    input.base_url = stub.url();
    configure(&controller.docs, Some(controller.secrets.as_ref()), input).unwrap();
    let site = DocSite::start(fixture_pages());
    let library = controller
        .docs
        .add_library("change-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    run_jobs(&controller, &site_config(&site)).unwrap();
    assert_eq!(coverage(&controller, "embed-model-a"), (2, 2));

    // Switch the model: old vectors can never match again.
    let mut input = stub_settings("embed-model-b");
    input.base_url = stub.url();
    configure(&controller.docs, Some(controller.secrets.as_ref()), input).unwrap();
    let jobs = controller.docs.jobs(Some("change-site")).unwrap();
    let reembed: Vec<_> = jobs
        .iter()
        .filter(|job| job.kind == JobKind::Embed)
        .collect();
    assert_eq!(reembed.len(), 1, "a re-embed job must be queued: {jobs:?}");
    assert_eq!(reembed[0].state, JobState::Queued);
    assert_eq!(coverage(&controller, "embed-model-b"), (0, 2));
    let versions = controller.docs.versions(library.id).unwrap();
    assert_eq!(versions[0].state, VersionState::Stale);
    let output = search_tool(&controller, "feline care");
    assert!(
        output.contains("vectors cover 0 of 2"),
        "the coverage gap must be stated: {output}"
    );

    // The re-embed job restores coverage for the new model.
    run_jobs(&controller, &site_config(&site)).unwrap();
    assert_eq!(coverage(&controller, "embed-model-b"), (2, 2));
    let versions = controller.docs.versions(library.id).unwrap();
    assert_eq!(versions[0].state, VersionState::Indexed);
    site.stop();
    stub.stop();
}

#[test]
fn embedding_batches_record_usage_rows_under_the_capability_label() {
    let controller = controller_for("dc3-usage");
    let stub = StubEmbed::start();
    let mut input = stub_settings("embed-model-a");
    input.base_url = stub.url();
    configure(&controller.docs, Some(controller.secrets.as_ref()), input).unwrap();
    let site = DocSite::start(fixture_pages());
    let library = controller
        .docs
        .add_library("usage-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    run_jobs(&controller, &site_config(&site)).unwrap();
    let rows = usage_rows_with_model(&controller, &label("embed-model-a"));
    assert_eq!(rows.len(), 1, "one batch of two chunks is one usage row");
    assert!(rows[0]["id"]
        .as_str()
        .unwrap()
        .starts_with("capability-request-docs-embed-batch-"));
    assert_eq!(
        rows[0]["sample"]["input_tokens"],
        json!(STUB_USAGE_PROMPT_TOKENS),
        "the row must record the usage the provider reported"
    );
    assert!(
        rows[0]["sample"]["cost"].is_null(),
        "local cost stays honestly unknown"
    );
    site.stop();
    stub.stop();
}

#[test]
fn a_failed_batch_settles_its_usage_row_and_a_retry_records_the_real_result() {
    let controller = controller_for("dc3-embed-retry");
    let stub = StubEmbed::start();
    let mut input = stub_settings("embed-model-a");
    input.base_url = stub.url();
    configure(&controller.docs, Some(controller.secrets.as_ref()), input).unwrap();
    stub.fail("stub provider is down");
    let site = DocSite::start(fixture_pages());
    let library = controller
        .docs
        .add_library("retry-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    run_jobs(&controller, &site_config(&site)).unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Failed, "{:?}", job.error);
    // The failed batch settled its row as a zero-charge call instead of
    // leaving it pending forever.
    let rows = usage_rows_with_model(&controller, &label("embed-model-a"));
    assert_eq!(rows.len(), 1, "one batch is one usage row");
    assert_eq!(
        rows[0]["sample"]["cost"],
        json!(0.0),
        "the failed batch must be settled at zero"
    );
    // The provider recovers and the fetch runs again: the pages stay stored,
    // the retry embeds them, and the row records the provider's real report.
    stub.recover();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    run_jobs(&controller, &site_config(&site)).unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    let rows = usage_rows_with_model(&controller, &label("embed-model-a"));
    assert_eq!(rows.len(), 1, "the retry must not add a second row");
    assert_eq!(
        rows[0]["sample"]["input_tokens"],
        json!(STUB_USAGE_PROMPT_TOKENS),
        "the retry must record the usage the provider reported"
    );
    assert!(
        rows[0]["sample"]["cost"].is_null(),
        "local cost stays honestly unknown"
    );
    site.stop();
    stub.stop();
}

#[test]
fn a_probe_failure_fails_the_save_with_the_provider_reason() {
    let controller = controller_for("dc3-probe-fail");
    let stub = StubEmbed::start();
    stub.fail("stub provider is down");
    let mut input = stub_settings("embed-model-a");
    input.base_url = stub.url();
    let error = configure(&controller.docs, Some(controller.secrets.as_ref()), input).unwrap_err();
    assert!(error.contains("stub provider is down"), "{error}");
    assert!(controller.docs.embed_settings().unwrap().is_none());
    stub.stop();
}

#[test]
fn an_api_key_is_stored_as_a_named_secret_and_sent() {
    let controller = controller_for("dc3-key");
    let stub = StubEmbed::start();
    stub.require_auth("Bearer test-key-123");
    let mut input = stub_settings("embed-model-a");
    input.base_url = stub.url();
    input.api_key = Some("test-key-123".to_string());
    let settings = configure(&controller.docs, Some(controller.secrets.as_ref()), input).unwrap();
    let name = settings
        .secret_name
        .clone()
        .expect("a named secret reference");
    assert_eq!(
        controller.secrets.resolve_named("docs", &name).unwrap(),
        "test-key-123"
    );
    let site = DocSite::start(fixture_pages());
    let library = controller
        .docs
        .add_library("key-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    run_jobs(&controller, &site_config(&site)).unwrap();
    let requests = stub.requests();
    assert!(
        requests.len() >= 2,
        "probe and batch both ran: {requests:?}"
    );
    for request in &requests {
        assert_eq!(request.auth.as_deref(), Some("Bearer test-key-123"));
    }
    site.stop();
    stub.stop();
}

#[test]
fn a_cancel_during_the_embeddings_phase_ends_the_job_canceled() {
    let controller = controller_for("dc3-embed-cancel");
    let stub = StubEmbed::start();
    let mut input = stub_settings("embed-model-a");
    input.base_url = stub.url();
    configure(&controller.docs, Some(controller.secrets.as_ref()), input).unwrap();
    let site = DocSite::start(fixture_pages());
    let library = controller
        .docs
        .add_library("cancel-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    let job = controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    let job_id = job.id.clone();
    // The fixture crawls the entry point plus two pages. Cancel after the
    // last page, so the crawl completes and the embeddings phase meets the
    // request between batches instead of reporting a false Done.
    let calls = AtomicU32::new(0);
    let cancel_store = controller.docs.clone();
    let cancel_id = job_id.clone();
    let mut hook = move || {
        if calls.fetch_add(1, Ordering::Relaxed) >= 2 {
            cancel_store.request_job_cancel(&cancel_id).unwrap();
        }
    };
    let context = harness::docs_cache::JobContext {
        store: &controller.docs,
        effects: &controller.effects,
        resources: controller.resources.clone(),
        config: site_config(&site),
        usage: Some(controller.usage.as_ref()),
        secrets: Some(controller.secrets.as_ref()),
    };
    context.run_pending_with_hook(&mut hook).unwrap();
    let job = controller.docs.job(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Canceled, "{:?}", job.error);
    assert_eq!(coverage(&controller, "embed-model-a"), (0, 2));
    site.stop();
    stub.stop();
}

#[test]
fn a_replayed_embedding_does_not_charge_twice() {
    let controller = controller_for("dc3-replay");
    let stub = StubEmbed::start();
    let mut input = stub_settings("embed-model-a");
    input.base_url = stub.url();
    configure(&controller.docs, Some(controller.secrets.as_ref()), input).unwrap();
    let site = DocSite::start(fixture_pages());
    let library = controller
        .docs
        .add_library("replay-site", SourceKind::Website, &site.url("/"))
        .unwrap();
    controller
        .docs
        .create_job(JobKind::Fetch, library.id, None)
        .unwrap();
    run_jobs(&controller, &site_config(&site)).unwrap();
    assert_eq!(coverage(&controller, "embed-model-a"), (2, 2));

    // Lose the vectors, as a model change would, then re-embed them.
    controller
        .docs
        .delete_vectors_for_model(&label("embed-model-a"))
        .unwrap();
    assert_eq!(coverage(&controller, "embed-model-a"), (0, 2));
    controller
        .docs
        .create_job(JobKind::Embed, library.id, None)
        .unwrap();
    run_jobs(&controller, &site_config(&site)).unwrap();
    assert_eq!(coverage(&controller, "embed-model-a"), (2, 2));
    let rows = usage_rows_with_model(&controller, &label("embed-model-a"));
    assert_eq!(rows.len(), 1, "a replay must not double charge: {rows:?}");
    site.stop();
    stub.stop();
}
