//! The embedding provider client and the embeddings phase of docs jobs.
//!
//! v1 speaks the OpenAI-compatible embeddings API only, which covers local
//! llama.cpp and Ollama servers and most hosted services. The API key is a
//! named secret in the secret store and is never shown in output or logs.
//! Embedding batches of at most 64 chunks go through the effect ledger and
//! the usage ledger with stable keys, so a replay can neither double-charge
//! nor double-insert. Cost stays unknown for a provider that does not
//! report it, and the usage row says so.

use crate::agent::InferenceMeasurements;
use crate::docs_cache::store::{DocsStore, EmbedSettings};
use crate::effect::{effect_key, EffectLedger};
use crate::secret_store::SecretStore;
use crate::usage::{UsageDetails, UsageLedger, UsageRecord, UsageSample};
use chrono::Utc;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

/// Chunks per embedding request. The design fixes the default at 64.
pub const EMBED_BATCH_CHUNKS: usize = 64;

/// The probe input sent once when saving the settings. A failing probe
/// fails the save with the provider's own reason.
const PROBE_INPUT: &str = "entropy documentation cache probe";
const EMBED_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_DIM: i64 = 16_384;
/// The secret store project that holds docs embedding keys.
pub const SECRET_PROJECT: &str = "docs";

/// What an operator may pass when saving the embedding settings.
pub struct EmbedInput {
    /// A label for the provider; it names the usage rows and the secret.
    pub provider: String,
    /// The OpenAI-compatible API root, for example http://127.0.0.1:1234/v1.
    pub base_url: String,
    /// The embedding model id the provider serves.
    pub model: String,
    /// The API key value, stored as a named secret. None keeps an existing
    /// secret of the same provider and leaves a local provider keyless.
    pub api_key: Option<String>,
}

/// The stable name of the secret that holds one provider's key.
pub fn secret_name_for(provider: &str) -> String {
    format!("docs-embed-{provider}")
}

/// Save the embedding settings: store the key as a named secret, probe the
/// provider once, and record the model id and vector dimension only when
/// the probe succeeds. When the provider or model changes, vectors of the
/// old model are marked stale and a re-embed job is queued for every
/// library that holds chunks.
pub fn configure(
    docs: &DocsStore,
    secrets: Option<&SecretStore>,
    input: EmbedInput,
) -> Result<EmbedSettings, String> {
    let provider = input.provider.trim();
    if provider.is_empty() || provider.chars().count() > 200 {
        return Err("embedding provider must be 1 to 200 characters".into());
    }
    let model = input.model.trim();
    if model.is_empty() || model.chars().count() > 200 {
        return Err("embedding model must be 1 to 200 characters".into());
    }
    let base_url = input.base_url.trim().trim_end_matches('/');
    let url = url::Url::parse(base_url)
        .map_err(|_| format!("embedding base URL {base_url:?} is not a URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("embedding base URL must be http or https".into());
    }

    let existing = docs.embed_settings()?;
    let secret_name = match input.api_key.as_deref().map(str::trim) {
        Some(key) if !key.is_empty() => {
            let secrets = secrets.ok_or("a secret store is required to save an API key")?;
            let name = secret_name_for(provider);
            secrets.save_named(SECRET_PROJECT, &name, key)?;
            Some(name)
        }
        _ => existing
            .as_ref()
            .filter(|old| old.provider == provider)
            .and_then(|old| old.secret_name.clone()),
    };

    let settings = EmbedSettings {
        provider: provider.to_string(),
        base_url: url.to_string(),
        model: model.to_string(),
        secret_name,
        dim: 0,
        probed_at: Utc::now(),
    };
    // Probe before saving: a failing probe fails the save with the
    // provider's reason, and the recorded dimension comes from the reply.
    let key = resolve_key(&settings, secrets)?;
    let dim = probe(&settings, key.as_deref())?;
    let settings = EmbedSettings {
        dim,
        probed_at: Utc::now(),
        ..settings
    };
    docs.save_embed_settings(&settings)?;

    if let Some(old) = existing {
        if old.provider != settings.provider || old.model != settings.model {
            let old_label = old.model_label();
            docs.delete_vectors_for_model(&old_label)?;
            for library_id in docs.libraries_with_chunks()? {
                docs.mark_library_versions_stale(library_id)?;
                docs.create_job(crate::docs_cache::jobs::JobKind::Embed, library_id, None)?;
            }
        }
    }
    Ok(settings)
}

/// Read the provider key from the secret store, when the settings name one.
pub fn resolve_key(
    settings: &EmbedSettings,
    secrets: Option<&SecretStore>,
) -> Result<Option<String>, String> {
    match settings.secret_name.as_deref() {
        None => Ok(None),
        Some(name) => {
            let secrets = secrets.ok_or("the secret store is unavailable")?;
            secrets
                .resolve_named(SECRET_PROJECT, name)
                .map_err(|err| format!("the embedding secret could not be read: {err}"))
                .map(Some)
        }
    }
}

/// One small request that proves the provider works and reports the vector
/// dimension. The dimension is recorded; nothing else is kept.
pub fn probe(settings: &EmbedSettings, key: Option<&str>) -> Result<u32, String> {
    let (vectors, _usage) = embed_texts_raw(
        &settings.base_url,
        &settings.model,
        key,
        &[PROBE_INPUT.to_string()],
    )
    .map_err(|failure| failure.message)?;
    let vector = vectors
        .into_iter()
        .next()
        .ok_or("the embedding provider returned no vector for the probe")?;
    if vector.is_empty() || vector.len() as i64 > MAX_DIM {
        return Err(format!(
            "the embedding provider returned an implausible dimension ({})",
            vector.len()
        ));
    }
    Ok(vector.len() as u32)
}

/// What the provider reported for one embedding request. The OpenAI-compatible
/// API counts the inputs as prompt tokens; a provider that reports nothing
/// leaves the field None, and the usage row says so.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmbedUsage {
    /// Input (prompt) tokens counted by the provider, when it reports them.
    pub prompt_tokens: Option<u64>,
}

/// The failure of one embedding call. `category` is a short safe label for
/// diagnostics: a provider message can echo the query back, so callers that
/// surface the failure to models or logs use the category, never the text.
/// `usage` is what the provider reported before the reply was rejected; a
/// 200 reply with a wrong dimension or a broken body still counts as a
/// charged attempt, so the usage is preserved when it was reported.
pub struct EmbedFailure {
    /// A safe short category, e.g. `transport`, `http 500`, `invalid reply`.
    pub category: String,
    /// The full reason, for internal error paths only.
    pub message: String,
    /// The provider's usage report, when it reported anything.
    pub usage: EmbedUsage,
}

/// Embed a batch of texts with the configured model. Every returned vector
/// must have the dimension the probe recorded, and the provider's usage
/// report (when it sends one) comes back with the vectors.
pub fn embed_texts(
    settings: &EmbedSettings,
    key: Option<&str>,
    texts: &[String],
) -> Result<(Vec<Vec<f32>>, EmbedUsage), String> {
    embed_texts_tracked(settings, key, texts).map_err(|failure| failure.message)
}

/// Embed like [`embed_texts`], but a rejected reply comes back with the
/// provider's usage report attached, so a settled attempt never loses a
/// charge the provider already reported.
pub(crate) fn embed_texts_tracked(
    settings: &EmbedSettings,
    key: Option<&str>,
    texts: &[String],
) -> Result<(Vec<Vec<f32>>, EmbedUsage), EmbedFailure> {
    let (vectors, usage) = embed_texts_raw(&settings.base_url, &settings.model, key, texts)?;
    for vector in &vectors {
        if vector.len() != settings.dim as usize {
            return Err(EmbedFailure {
                category: "dimension mismatch".into(),
                message: format!(
                    "the embedding model returned {}-dimensional vectors; the configured model is {}-dimensional",
                    vector.len(),
                    settings.dim
                ),
                usage,
            });
        }
    }
    Ok((vectors, usage))
}

/// The raw OpenAI-compatible call: POST {base_url}/embeddings with the
/// model id and the inputs, returned in input order.
fn embed_texts_raw(
    base_url: &str,
    model: &str,
    key: Option<&str>,
    texts: &[String],
) -> Result<(Vec<Vec<f32>>, EmbedUsage), EmbedFailure> {
    let url = format!("{}/embeddings", base_url.trim_end_matches('/'));
    let client = reqwest::blocking::Client::builder()
        .timeout(EMBED_TIMEOUT)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("entropy-harness docs-embed")
        .build()
        .map_err(|err| EmbedFailure {
            category: "client".into(),
            message: format!("embedding client: {err}"),
            usage: EmbedUsage::default(),
        })?;
    let mut request = client
        .post(&url)
        .json(&json!({"model": model, "input": texts}));
    if let Some(key) = key.filter(|key| !key.is_empty()) {
        request = request.bearer_auth(key);
    }
    let response = request.send().map_err(|err| EmbedFailure {
        category: "transport".into(),
        message: format!("embedding request to {url} failed: {err}"),
        usage: EmbedUsage::default(),
    })?;
    let status = response.status();
    let body = response.text().map_err(|err| EmbedFailure {
        category: "transport".into(),
        message: format!("embedding response could not be read: {err}"),
        usage: EmbedUsage::default(),
    })?;
    if !status.is_success() {
        return Err(provider_error(status.as_u16(), &body));
    }
    let parsed: Value = serde_json::from_str(&body).map_err(|_| EmbedFailure {
        category: "invalid reply".into(),
        message: format!("embedding provider replied with invalid JSON ({body})"),
        usage: EmbedUsage::default(),
    })?;
    // The usage field is optional: a provider that reports nothing leaves
    // prompt_tokens None, and the usage row says so.
    let usage = EmbedUsage {
        prompt_tokens: parsed
            .get("usage")
            .and_then(Value::as_object)
            .and_then(|usage| usage.get("prompt_tokens"))
            .and_then(Value::as_u64),
    };
    let invalid_reply = |message: String| EmbedFailure {
        category: "invalid reply".into(),
        message,
        usage,
    };
    let data = parsed
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid_reply("the embedding provider reply has no data array".into()))?;
    if data.len() != texts.len() {
        return Err(invalid_reply(format!(
            "the embedding provider returned {} vectors for {} inputs",
            data.len(),
            texts.len()
        )));
    }
    let mut indexed: Vec<(i64, Vec<f32>)> = Vec::with_capacity(data.len());
    for item in data {
        let index = item.get("index").and_then(Value::as_i64).ok_or_else(|| {
            invalid_reply("the embedding provider reply has an entry without an index".into())
        })?;
        let embedding = item
            .get("embedding")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                invalid_reply(
                    "the embedding provider reply has an entry without an embedding".into(),
                )
            })?;
        let mut vector = Vec::with_capacity(embedding.len());
        for value in embedding {
            let value = value.as_f64().ok_or_else(|| {
                invalid_reply(
                    "the embedding provider reply holds a non-numeric vector element".into(),
                )
            })?;
            if !value.is_finite() {
                return Err(invalid_reply(
                    "the embedding provider reply holds a non-finite vector".into(),
                ));
            }
            vector.push(value as f32);
        }
        indexed.push((index, vector));
    }
    indexed.sort_by_key(|(index, _)| *index);
    Ok((
        indexed.into_iter().map(|(_, vector)| vector).collect(),
        usage,
    ))
}

/// Surface the provider's own reason from an error reply. The category stays
/// safe: the status code only, never the body text, which can echo the query.
fn provider_error(status: u16, body: &str) -> EmbedFailure {
    let parsed: Value = serde_json::from_str(body).unwrap_or_default();
    let message = parsed
        .pointer("/error/message")
        .and_then(Value::as_str)
        .filter(|message| !message.trim().is_empty())
        .unwrap_or(body);
    EmbedFailure {
        category: format!("http {status}"),
        message: format!("embedding provider returned HTTP {status}: {message}"),
        usage: EmbedUsage::default(),
    }
}

/// Honest report of one embeddings run. Every number is actual work done.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmbedReport {
    /// Chunks that received a vector in this run.
    pub chunks: u64,
    /// Provider batches sent in this run.
    pub batches: u64,
}

/// Embed every chunk of one library (or one version) that has no vector
/// for the configured model, in batches of at most `EMBED_BATCH_CHUNKS`.
///
/// The vectors table is the source of truth for what still needs a vector;
/// the effect ledger records the intent and outcome of every batch under a
/// stable key derived from the chunk content hashes and the model; the
/// usage ledger fences the charge, so a replay of the same content with
/// the same model never charges twice. Cancellation is honored between
/// batches, and the worker heartbeats between them too.
pub fn embed_missing(
    store: &DocsStore,
    effects: &EffectLedger,
    usage: Option<&UsageLedger>,
    secrets: Option<&SecretStore>,
    settings: &EmbedSettings,
    job_id: &str,
    library_id: i64,
    version_id: Option<i64>,
) -> Result<EmbedReport, String> {
    let model_id = settings.model_label();
    let key = resolve_key(settings, secrets)?;
    let mut report = EmbedReport::default();
    loop {
        if store
            .job(job_id)
            .map_err(|err| err.to_string())?
            .map(|job| job.cancel_requested)
            .unwrap_or(false)
        {
            break;
        }
        let batch = store.chunks_needing_vectors(
            &model_id,
            library_id,
            version_id,
            EMBED_BATCH_CHUNKS as i64,
        )?;
        if batch.is_empty() {
            break;
        }
        let digest = batch_digest(&batch);
        let effect = effect_key(&["docs-embed-v1", &model_id, &digest]);
        effects
            .begin(&effect, job_id)
            .map_err(|err| format!("embedding intent: {err}"))?;
        // Persist the charge intent before the effect. The row id carries
        // the capability-request prefix so accounting treats the batch like
        // other capability calls. A duplicate id means an earlier attempt
        // already wrote this row; the work below still runs and settles it,
        // because the vectors may be missing.
        let usage_id = format!("capability-request-docs-embed-batch-{effect}");
        if let Some(usage) = usage {
            match usage.record_with_details(
                &UsageRecord {
                    id: usage_id.clone(),
                    session_id: String::new(),
                    attempt_id: String::new(),
                    agent: "docs-cache".to_string(),
                    model: model_id.clone(),
                    sample: UsageSample::default(),
                    recorded_at: Utc::now(),
                },
                &UsageDetails {
                    model_id: Some(model_id.clone()),
                    errors: 1,
                    ..UsageDetails::default()
                },
            ) {
                Ok(()) => {}
                Err(err) if err.contains("UNIQUE constraint") => {}
                Err(err) => return Err(format!("embedding usage row: {err}")),
            }
        }
        let texts: Vec<String> = batch.iter().map(|(_, _, text)| text.clone()).collect();
        let started = Instant::now();
        let (vectors, provider_usage) = match embed_texts(settings, key.as_deref(), &texts) {
            Ok(result) => result,
            Err(err) => {
                // A failed batch must not leave its row pending forever:
                // settle it as a zero-charge call, like other capability
                // paths do. A retry starts from a settled row and
                // overwrites it with the real result.
                if let Some(usage) = usage {
                    usage
                        .finish_request(
                            &usage_id,
                            &UsageSample {
                                cost: Some(0.0),
                                ..UsageSample::default()
                            },
                            InferenceMeasurements {
                                requests: 1,
                                errors: 1,
                                ..InferenceMeasurements::default()
                            },
                        )
                        .map_err(|err| format!("embedding usage settle: {err}"))?;
                }
                return Err(format!("embedding batch failed: {err}"));
            }
        };
        let latency_ms = started.elapsed().as_millis() as u64;
        for ((chunk_id, _, _), vector) in batch.iter().zip(vectors.iter()) {
            store.store_vector(*chunk_id, &model_id, vector.len() as u32, vector)?;
        }
        effects
            .complete(
                &effect,
                &format!("embedded {} chunks with {model_id}", batch.len()),
            )
            .map_err(|err| format!("embedding outcome: {err}"))?;
        // Settle the row with what the provider actually reported. Cost stays
        // unknown (None) for a provider that does not report it, and the row
        // says so; a retry overwrites the failed attempt's zero settlement.
        if let Some(usage) = usage {
            let sample = match provider_usage.prompt_tokens {
                Some(tokens) => UsageSample {
                    input_tokens: tokens,
                    latency_ms,
                    ..UsageSample::default()
                },
                None => UsageSample::default(),
            };
            usage
                .finish_request(
                    &usage_id,
                    &sample,
                    InferenceMeasurements {
                        requests: 1,
                        ..InferenceMeasurements::default()
                    },
                )
                .map_err(|err| format!("embedding usage settle: {err}"))?;
        }
        store.job_heartbeat(job_id)?;
        report.chunks += batch.len() as u64;
        report.batches += 1;
    }
    Ok(report)
}

/// A stable digest of the batch's chunk content hashes, in chunk order.
/// The same content with the same model always produces the same key.
fn batch_digest(batch: &[(i64, String, String)]) -> String {
    let mut hash = Sha256::new();
    for (_, content_hash, _) in batch {
        hash.update(content_hash.as_bytes());
        hash.update([0]);
    }
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Re-embed everything a library is missing for the configured model, then
/// restore stale versions to indexed. Used by embed jobs and by the fetch
/// and index jobs after their pages are stored.
pub fn embed_library(
    ctx: &crate::docs_cache::jobs::JobContext<'_>,
    job_id: &str,
    library_id: i64,
    version_id: Option<i64>,
) -> Result<EmbedReport, String> {
    let Some(settings) = ctx.store.embed_settings()? else {
        return Ok(EmbedReport::default());
    };
    let report = embed_missing(
        ctx.store,
        ctx.effects,
        ctx.usage,
        ctx.secrets,
        &settings,
        job_id,
        library_id,
        version_id,
    )?;
    match version_id {
        Some(version_id) => {
            ctx.store.restore_version_indexed(version_id)?;
        }
        None => {
            ctx.store.restore_library_versions_indexed(library_id)?;
        }
    }
    Ok(report)
}
