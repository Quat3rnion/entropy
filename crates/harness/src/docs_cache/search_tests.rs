//! Crate-private accounting and privacy tests for the paid query-embedding
//! path. A loopback stub speaks the OpenAI-compatible embeddings API with
//! deterministic bag-of-words vectors, so no real network is touched. The
//! tests drive the real search and tool surfaces with the real spending
//! identity a run carries, so no public test helper is needed.

use crate::controller::Controller;
use crate::docs_cache::embed::EmbedInput;
use crate::docs_cache::search::{search_hybrid, SearchMode};
use crate::docs_cache::store::{
    CheckState, EmbedSettings, SourceKind, VersionOrigin, VersionState,
};
use crate::docs_cache::tools::docs_search;
use crate::docs_cache::{FetchConfig, JobContext, JobKind};
use crate::spending::{ProjectLimit, RunSpend};
use crate::usage::{UsageDetails, UsageKind};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tiny_http::{Response, Server, StatusCode};

const STUB_PROVIDER: &str = "stub-provider";
const STUB_DIM: usize = 32;
/// The usage the stub provider reports: a fixed token count, so a test can
/// prove the provider's real report reaches the usage ledger.
const STUB_USAGE_PROMPT_TOKENS: u64 = 1234;

#[derive(Default)]
struct StubState {
    fail: Option<String>,
    /// Report no usage field at all.
    no_usage: bool,
    /// Report tokens beyond SQLite's signed range, so settlement fails.
    huge_tokens: bool,
    /// Return vectors of the wrong dimension with a valid usage report.
    bad_dim: bool,
}

/// A loopback OpenAI-compatible embeddings provider. Vectors are a
/// deterministic bag of hashed words with a small synonym map, so semantic
/// hits are predictable without a real model.
struct StubEmbed {
    port: u16,
    state: Arc<Mutex<StubState>>,
    requests: Arc<Mutex<usize>>,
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
        let requests = Arc::new(Mutex::new(0usize));
        let done = Arc::new(AtomicBool::new(false));
        let (thread_state, thread_requests, thread_done) =
            (state.clone(), requests.clone(), done.clone());
        let handle = std::thread::Builder::new()
            .name("search-stub-embed".into())
            .spawn(move || {
                while !thread_done.load(Ordering::Relaxed) {
                    let Ok(Some(mut request)) = server.recv_timeout(Duration::from_millis(100))
                    else {
                        continue;
                    };
                    let mut body = String::new();
                    let _ = request.as_reader().read_to_string(&mut body);
                    let reply = {
                        let state = thread_state.lock().unwrap();
                        *thread_requests.lock().unwrap() += 1;
                        if let Some(message) = &state.fail {
                            Response::from_string(
                                json!({"error": {"message": message.clone()}}).to_string(),
                            )
                            .with_status_code(StatusCode(500))
                        } else {
                            let parsed: serde_json::Value =
                                serde_json::from_str(&body).unwrap_or_default();
                            let model = parsed["model"].as_str().unwrap_or_default().to_string();
                            let inputs: Vec<String> = match parsed["input"].as_array() {
                                Some(items) => items
                                    .iter()
                                    .map(|item| item.as_str().unwrap_or_default().to_string())
                                    .collect(),
                                None => {
                                    vec![parsed["input"].as_str().unwrap_or_default().to_string()]
                                }
                            };
                            let dim = if state.bad_dim {
                                STUB_DIM / 2
                            } else {
                                STUB_DIM
                            };
                            let data: Vec<serde_json::Value> = inputs
                                .iter()
                                .enumerate()
                                .map(|(index, text)| {
                                    json!({"index": index, "embedding": stub_embedding(text, dim)})
                                })
                                .collect();
                            let usage = if state.no_usage {
                                serde_json::Value::Null
                            } else {
                                let tokens = if state.huge_tokens {
                                    u64::MAX
                                } else {
                                    STUB_USAGE_PROMPT_TOKENS
                                };
                                json!({"prompt_tokens": tokens, "total_tokens": tokens})
                            };
                            Response::from_string(
                                json!({"data": data, "model": model, "usage": usage}).to_string(),
                            )
                        }
                    };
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

    fn skip_usage(&self) {
        self.state.lock().unwrap().no_usage = true;
    }

    fn huge_tokens(&self) {
        self.state.lock().unwrap().huge_tokens = true;
    }

    fn wrong_dim(&self) {
        self.state.lock().unwrap().bad_dim = true;
    }

    fn request_count(&self) -> usize {
        *self.requests.lock().unwrap()
    }

    fn stop(self) {
        self.done.store(true, Ordering::Relaxed);
        let _ = self.handle.join();
    }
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

/// Row ids for assertion messages; StatsRecord has no Debug impl.
fn row_ids(rows: &[crate::usage::StatsRecord]) -> Vec<String> {
    rows.iter().map(|row| row.usage.id.clone()).collect()
}

/// A controller fixture with the two-page docs cache and, optionally, a
/// configured stub provider whose vectors cover the fixture chunks.
struct Fixture {
    controller: Controller,
    stub: StubEmbed,
    project: String,
}

impl Fixture {
    fn new(name: &str, with_provider: bool) -> Self {
        let controller = Controller::open_fixture(&Controller::scratch(name), 1).unwrap();
        let project = controller.board.create_project("docs-search").unwrap().id;
        let library = controller
            .docs
            .add_library("docs", SourceKind::Local, "/nowhere")
            .unwrap();
        let version = controller
            .docs
            .ensure_version(
                library.id,
                "local",
                VersionState::Indexed,
                VersionOrigin::Manual,
            )
            .unwrap();
        controller
            .docs
            .store_page(
                version,
                "x.md",
                "text/markdown",
                "X",
                "# Feline care\n\nFeline care basics for new owners.\n",
                None,
                None,
                CheckState::Ok,
            )
            .unwrap();
        controller
            .docs
            .store_page(
                version,
                "y.md",
                "text/markdown",
                "Y",
                "# Cat care\n\nCat care means feeding and fresh water every day.\n",
                None,
                None,
                CheckState::Ok,
            )
            .unwrap();
        let stub = StubEmbed::start();
        if with_provider {
            crate::docs_cache::embed::configure(
                &controller.docs,
                None,
                EmbedInput {
                    provider: STUB_PROVIDER.to_string(),
                    base_url: stub.url(),
                    model: "embed-model-a".to_string(),
                    api_key: None,
                },
            )
            .unwrap();
            // Embed the fixture chunks through the real job path, so the
            // vector index covers them.
            controller
                .docs
                .create_job(JobKind::Embed, library.id, None)
                .unwrap();
            let context = JobContext {
                store: &controller.docs,
                effects: &controller.effects,
                resources: controller.resources.clone(),
                config: FetchConfig {
                    allowlist: vec![],
                    controller_address: None,
                    politeness_ms: Some(0),
                },
                usage: Some(controller.usage.as_ref()),
                secrets: None,
            };
            context.run_pending().unwrap();
        }
        Self {
            controller,
            stub,
            project,
        }
    }

    fn settings(&self) -> EmbedSettings {
        self.controller
            .docs
            .embed_settings()
            .unwrap()
            .expect("a configured provider")
    }

    /// The spending identity a docs run carries: the query embedding attempt
    /// is attributed to this run.
    fn spend(&self) -> RunSpend<'_> {
        RunSpend {
            controller: &self.controller,
            project: &self.project,
            card: None,
            session: "search-session",
            attempt: "search-attempt",
            agent: "docs-cache",
            call_budget: None,
            details: UsageDetails {
                project_id: Some(self.project.clone()),
                kind: UsageKind::Other,
                ..UsageDetails::default()
            },
        }
    }

    fn query_rows(&self) -> Vec<crate::usage::StatsRecord> {
        self.controller
            .usage
            .stats_records(
                None,
                None,
                None,
                None,
                None,
                None,
                chrono::Utc::now(),
                false,
            )
            .unwrap()
            .into_iter()
            .filter(|row| {
                row.usage
                    .id
                    .starts_with("capability-request-docs-query-embed-")
            })
            .collect()
    }

    fn search(&self, query: &str, spend: Option<&RunSpend<'_>>, limit: usize) -> Vec<String> {
        let outcome = search_hybrid(
            &self.controller.docs,
            query,
            None,
            None,
            &self.settings(),
            None,
            spend,
            limit,
        )
        .unwrap();
        assert_eq!(outcome.mode, SearchMode::Hybrid);
        outcome
            .hits
            .iter()
            .map(|hit| hit.page_uri.clone())
            .collect()
    }
}

#[test]
fn a_query_embedding_attempt_is_attributed_unpriced_and_query_free() {
    let fixture = Fixture::new("search-attributed", true);
    let spend = fixture.spend();
    let hits = fixture.search("feline care", Some(&spend), 10);
    assert!(
        hits.iter().any(|uri| uri.contains("x.md")),
        "the full-text hit must survive: {hits:?}"
    );
    assert!(
        hits.iter().any(|uri| uri.contains("y.md")),
        "hybrid search must find the semantic hit: {hits:?}"
    );
    let rows = fixture.query_rows();
    assert_eq!(
        rows.len(),
        1,
        "one paid query attempt is one row: {:?}",
        row_ids(&rows)
    );
    assert_eq!(rows[0].usage.session_id, "search-session");
    assert_eq!(rows[0].usage.attempt_id, "search-attempt");
    assert_eq!(
        rows[0].details.project_id.as_deref(),
        Some(fixture.project.as_str())
    );
    assert_eq!(rows[0].usage.sample.input_tokens, STUB_USAGE_PROMPT_TOKENS);
    assert!(
        rows[0].usage.sample.cost.is_none(),
        "unknown cost stays unpriced"
    );
    assert!(rows[0].usage.sample.latency_ms > 0, "latency is recorded");
    let text = serde_json::to_string(&rows[0].usage).unwrap();
    assert!(
        !text.contains("feline"),
        "the row carries no query text: {text}"
    );
    // The row is visible under the project totals and not under another.
    let under_project = fixture
        .controller
        .usage
        .stats_records(
            Some(&fixture.project),
            None,
            None,
            None,
            None,
            None,
            chrono::Utc::now(),
            false,
        )
        .unwrap();
    assert!(under_project.iter().any(|row| row
        .usage
        .id
        .starts_with("capability-request-docs-query-embed-")));
    // A second identical search is another paid attempt: another row.
    let spend = fixture.spend();
    fixture.search("feline care", Some(&spend), 10);
    assert_eq!(
        fixture.query_rows().len(),
        2,
        "each attempt gets its own row"
    );
    fixture.stub.stop();
}

#[test]
fn tool_fallback_does_not_echo_the_query() {
    let fixture = Fixture::new("search-private-output", true);
    fixture.stub.fail("rejected zebraquark");
    let result = docs_search(
        &json!({"query": "zebraquark"}),
        Some(&fixture.controller.docs),
        None,
        Some(&fixture.spend()),
        4096,
    )
    .unwrap();
    assert!(result.output.contains("fts_only"));
    assert!(!result.output.contains("zebraquark"));
}

#[test]
fn a_provider_failure_is_unpriced_categorised_and_never_echoes_the_query() {
    let fixture = Fixture::new("search-failure", true);
    // The provider reflects a marker that is absent from the docs.
    fixture.stub.fail("rejected feline care zebraquark");
    let spend = fixture.spend();
    let outcome = search_hybrid(
        &fixture.controller.docs,
        "feline care",
        None,
        None,
        &fixture.settings(),
        None,
        Some(&spend),
        1,
    )
    .unwrap();
    assert_eq!(outcome.mode, SearchMode::FtsOnly);
    let reason = outcome.reason.expect("the fallback reason");
    assert!(
        reason.contains("http 500"),
        "the safe category must be stated: {reason}"
    );
    assert!(
        !reason.contains("zebraquark") && !reason.contains("feline"),
        "the provider's reflection must not reach the diagnostic: {reason}"
    );
    assert!(
        outcome.hits.len() <= 1,
        "the fallback respects the hit limit: {:?}",
        outcome.hits
    );
    let rows = fixture.query_rows();
    assert_eq!(rows.len(), 1, "{:?}", row_ids(&rows));
    assert!(
        rows[0].usage.sample.cost.is_none(),
        "a failed attempt stays unpriced, never zero: {:?}",
        row_ids(&rows)
    );
    fixture.stub.stop();
}

#[test]
fn a_charged_but_rejected_reply_keeps_the_reported_usage_unpriced() {
    let fixture = Fixture::new("search-dim", true);
    // A 200 reply with usage and the wrong dimension: charged, rejected.
    fixture.stub.wrong_dim();
    let spend = fixture.spend();
    let outcome = search_hybrid(
        &fixture.controller.docs,
        "feline care",
        None,
        None,
        &fixture.settings(),
        None,
        Some(&spend),
        10,
    )
    .unwrap();
    assert_eq!(outcome.mode, SearchMode::FtsOnly);
    assert!(
        outcome
            .reason
            .expect("reason")
            .contains("dimension mismatch"),
        "the safe category must be stated"
    );
    let rows = fixture.query_rows();
    assert_eq!(rows.len(), 1, "{:?}", row_ids(&rows));
    assert_eq!(
        rows[0].usage.sample.input_tokens,
        STUB_USAGE_PROMPT_TOKENS,
        "the reported usage of a rejected reply must be kept: {:?}",
        row_ids(&rows)
    );
    assert!(rows[0].usage.sample.cost.is_none(), "cost stays unpriced");
    fixture.stub.stop();
}

#[test]
fn a_successful_embedding_without_usage_still_records_latency() {
    let fixture = Fixture::new("search-latency", true);
    fixture.stub.skip_usage();
    let spend = fixture.spend();
    fixture.search("feline care", Some(&spend), 10);
    let rows = fixture.query_rows();
    assert_eq!(rows.len(), 1, "{:?}", row_ids(&rows));
    assert!(
        rows[0].usage.sample.latency_ms > 0,
        "a successful attempt must record its measured latency: {:?}",
        row_ids(&rows)
    );
    assert!(rows[0].usage.sample.cost.is_none(), "cost stays unpriced");
    fixture.stub.stop();
}

#[test]
fn a_failed_settlement_keeps_the_intent_and_never_resends() {
    let fixture = Fixture::new("search-settle", true);
    // Tokens beyond the ledger's signed range make the settlement fail.
    fixture.stub.huge_tokens();
    let before = fixture.stub.request_count();
    let spend = fixture.spend();
    let outcome = search_hybrid(
        &fixture.controller.docs,
        "feline care",
        None,
        None,
        &fixture.settings(),
        None,
        Some(&spend),
        10,
    )
    .unwrap();
    assert_eq!(outcome.mode, SearchMode::FtsOnly);
    let reason = outcome.reason.expect("the fallback reason");
    assert!(
        reason.contains("accounting failed"),
        "the accounting problem must be named: {reason}"
    );
    assert!(reason.contains("full-text only"), "{reason}");
    assert_eq!(
        fixture.stub.request_count(),
        before + 1,
        "the paid call must not be resent"
    );
    let rows = fixture.query_rows();
    assert_eq!(
        rows.len(),
        1,
        "the durable intent survives: {:?}",
        row_ids(&rows)
    );
    assert!(
        rows[0].usage.sample.cost.is_none(),
        "the pending row stays unpriced"
    );
    fixture.stub.stop();
}

#[test]
fn without_a_spending_identity_the_query_is_never_sent() {
    let fixture = Fixture::new("search-nospending", true);
    let before = fixture.stub.request_count();
    let outcome = search_hybrid(
        &fixture.controller.docs,
        "feline care",
        None,
        None,
        &fixture.settings(),
        None,
        None,
        10,
    )
    .unwrap();
    assert_eq!(outcome.mode, SearchMode::FtsOnly);
    assert!(
        outcome.reason.expect("reason").contains("was not sent"),
        "the skipped dispatch must be stated"
    );
    assert_eq!(
        fixture.stub.request_count(),
        before,
        "the query embedding must not be sent"
    );
    assert!(fixture.query_rows().is_empty(), "no row without a dispatch");
    fixture.stub.stop();
}

#[test]
fn a_spending_refusal_skips_the_paid_dispatch() {
    let fixture = Fixture::new("search-budget", true);
    // Block unpriced calls: the first query row makes the second search
    // unpriceable, so the spending policy must refuse the second dispatch.
    crate::spending::save_project(
        &fixture.controller,
        &fixture.project,
        &ProjectLimit {
            limit_usd: Some(100.0),
            daily_limit_usd: None,
            block_unpriced: true,
        },
    )
    .unwrap();
    let spend = fixture.spend();
    fixture.search("feline care", Some(&spend), 10);
    let before = fixture.stub.request_count();
    let spend = fixture.spend();
    let outcome = search_hybrid(
        &fixture.controller.docs,
        "feline care",
        None,
        None,
        &fixture.settings(),
        None,
        Some(&spend),
        10,
    )
    .unwrap();
    assert_eq!(outcome.mode, SearchMode::FtsOnly);
    let reason = outcome.reason.expect("the fallback reason");
    assert!(
        reason.contains("was not sent"),
        "the refused dispatch must be stated: {reason}"
    );
    assert_eq!(
        fixture.stub.request_count(),
        before,
        "a refused attempt must not be sent"
    );
    assert_eq!(fixture.query_rows().len(), 1, "no second row");
    fixture.stub.stop();
}

#[test]
fn the_coverage_gap_is_stated_when_vectors_do_not_cover_the_scope() {
    let fixture = Fixture::new("search-coverage", true);
    // Switch the model: the new model has no vectors, so the gap is stated.
    crate::docs_cache::embed::configure(
        &fixture.controller.docs,
        None,
        EmbedInput {
            provider: STUB_PROVIDER.to_string(),
            base_url: fixture.stub.url(),
            model: "embed-model-b".to_string(),
            api_key: None,
        },
    )
    .unwrap();
    let settings = fixture
        .controller
        .docs
        .embed_settings()
        .unwrap()
        .expect("a configured provider");
    let spend = fixture.spend();
    let outcome = search_hybrid(
        &fixture.controller.docs,
        "feline care",
        None,
        None,
        &settings,
        None,
        Some(&spend),
        10,
    )
    .unwrap();
    assert_eq!(outcome.mode, SearchMode::Hybrid);
    let coverage = outcome.coverage.expect("the coverage gap must be stated");
    assert!(coverage.contains("vectors cover 0 of"), "{coverage}");
    fixture.stub.stop();
}

#[test]
fn the_tool_surface_states_hybrid_and_full_text_modes_honestly() {
    // With a provider: hybrid mode, both hits.
    let fixture = Fixture::new("search-tool-hybrid", true);
    let spend = fixture.spend();
    let result = docs_search(
        &json!({"query": "feline care"}),
        Some(&fixture.controller.docs),
        None,
        Some(&spend),
        16384,
    )
    .unwrap();
    assert!(result.output.contains("mode: hybrid"), "{}", result.output);
    assert!(result.output.contains("x.md"), "{}", result.output);
    assert!(result.output.contains("y.md"), "{}", result.output);
    fixture.stub.stop();

    // Without a provider: the honest full-text floor.
    let plain = Fixture::new("search-tool-plain", false);
    let result = docs_search(
        &json!({"query": "feline care"}),
        Some(&plain.controller.docs),
        None,
        None,
        16384,
    )
    .unwrap();
    assert!(
        result.output.contains("mode: fts_only"),
        "{}",
        result.output
    );
    assert!(
        result
            .output
            .contains("no embedding provider is configured"),
        "{}",
        result.output
    );
    assert!(result.output.contains("x.md"), "{}", result.output);
    assert!(
        !result.output.contains("y.md"),
        "full text must not invent the semantic page: {}",
        result.output
    );
}
