//! Search over the local documentation cache.
//!
//! Full-text search is the honest floor: it works with no network and no
//! provider. When an embedding provider is configured, search also runs a
//! vector retrieval and fuses both rankings with reciprocal rank fusion.
//! The mode, the reason, and any coverage gap are always stated.

use crate::agent::{AgentError, InferenceMeasurements};
use crate::docs_cache::store::{DocsStore, EmbedSettings, RawHit};
use crate::spending::RunSpend;
use crate::usage::{UsageDetails, UsageRecord, UsageSample};
use chrono::Utc;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::time::Instant;

/// The full-text retrieval cap from the design: top 50 hits per query.
pub(crate) const FTS_FETCH_LIMIT: usize = 50;
/// The vector retrieval cap from the design: top 50 hits per query.
pub(crate) const VECTOR_FETCH_LIMIT: usize = 50;
/// The reciprocal rank fusion rank constant from the design: 60.
pub(crate) const RRF_RANK_CONSTANT: f64 = 60.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchMode {
    /// Full-text search only. A valid, working mode; say so.
    FtsOnly,
    /// Full-text search fused with vector search.
    Hybrid,
}

impl SearchMode {
    pub fn key(self) -> &'static str {
        match self {
            Self::FtsOnly => "fts_only",
            Self::Hybrid => "hybrid",
        }
    }
}

/// One search result with its honest mode, reason, and coverage.
pub(crate) struct SearchOutcome {
    pub mode: SearchMode,
    /// Why the search runs in this mode, when the mode is limited.
    pub reason: Option<String>,
    /// The vector coverage gap, when vectors do not cover every chunk in
    /// scope. Never a guess.
    pub coverage: Option<String>,
    /// Ranked hits, best first.
    pub hits: Vec<RawHit>,
}

/// Full-text search primitive: ranked BM25 hits, at most `limit`.
pub(crate) fn search_hits(
    store: &DocsStore,
    query: &str,
    library: Option<&str>,
    version: Option<&str>,
    limit: usize,
) -> Result<Vec<RawHit>, String> {
    let expr = match_expression(query);
    if expr.is_empty() {
        return Ok(Vec::new());
    }
    store.fts_query(&expr, library, version, limit)
}

/// The full-text-only search: no provider, or a caller that asked for the
/// floor. The reason is always stated.
pub(crate) fn search(
    store: &DocsStore,
    query: &str,
    library: Option<&str>,
    version: Option<&str>,
) -> Result<SearchOutcome, String> {
    Ok(SearchOutcome {
        mode: SearchMode::FtsOnly,
        reason: Some("no embedding provider is configured; results are full-text only".into()),
        coverage: None,
        hits: search_hits(store, query, library, version, FTS_FETCH_LIMIT)?,
    })
}

/// The hybrid search: two retrievals fused into one ranking.
///
/// Full text contributes its top 50 hits; the vector retrieval contributes
/// the top 50 cosine hits for the configured model; reciprocal rank fusion
/// with rank constant 60 produces one ranking, and the top `limit` hits
/// are returned. When the query embedding fails, the search degrades to
/// the honest full-text floor with the provider's reason.
///
/// The query embedding is a paid provider attempt. It is sent only with the
/// calling run's spending identity, so the ledger row carries the run
/// attribution (session, attempt, agent, project) and the attempt can be
/// checked against the run's limits. The row is a durable intent written
/// before the dispatch: when the ledger is missing or the insert fails, the
/// query is never sent and the search states the fallback. Settlement uses
/// the provider's report: an unknown amount stays unpriced (never zero),
/// latency is recorded even without tokens, and a failed settlement keeps
/// the intent pending, degrades to the floor and never resends. Diagnostics
/// carry no query text and no provider body text.
pub(crate) fn search_hybrid(
    store: &DocsStore,
    query: &str,
    library: Option<&str>,
    version: Option<&str>,
    settings: &EmbedSettings,
    key: Option<&str>,
    spend: Option<&RunSpend<'_>>,
    limit: usize,
) -> Result<SearchOutcome, String> {
    let expr = match_expression(query);
    if expr.is_empty() {
        // Nothing searchable: say so without calling the provider, and
        // never blame the missing provider for a query that has no words.
        return Ok(SearchOutcome {
            mode: SearchMode::FtsOnly,
            reason: Some("the query has no searchable words; nothing can match".into()),
            coverage: None,
            hits: Vec::new(),
        });
    }
    let full_text = store.fts_query(&expr, library, version, FTS_FETCH_LIMIT)?;
    // A paid dispatch needs a durable, attributed intent: the calling run's
    // spending identity carries the ledger and the attribution. Without one
    // the query is never sent, and the fallback is stated honestly.
    let Some(spend) = spend else {
        return Ok(full_text_floor(
            "no spending identity; the query embedding was not sent; results are full-text only",
            full_text,
            limit,
        ));
    };
    let usage_id = format!(
        "capability-request-docs-query-embed-{}",
        uuid::Uuid::new_v4()
    );
    let record = UsageRecord {
        id: usage_id.clone(),
        session_id: spend.session.into(),
        attempt_id: spend.attempt.into(),
        agent: spend.agent.into(),
        model: settings.model_label(),
        sample: UsageSample::default(),
        recorded_at: Utc::now(),
    };
    let details = UsageDetails {
        model_id: Some(settings.model_label()),
        errors: 1,
        ..spend.details.clone()
    };
    // Admission: the existing spending policy gates the paid dispatch under
    // the spend gate, exactly like other capability requests. A refusal or
    // a failed durable intent skips the send and keeps the floor.
    let admission = {
        let _guard = spend
            .controller
            .spend_gate
            .lock()
            .map_err(|err| format!("spend gate: {err}"))?;
        crate::card_run_lifecycle::permit(
            spend.controller,
            spend.project,
            spend.card,
            Some(spend.session),
            Utc::now(),
        )
        .map_err(|err| match err {
            AgentError::SpendingPaused(reason) => format!("spending policy: {reason}"),
            other => other.to_string(),
        })
        .and_then(|()| {
            spend
                .controller
                .usage
                .record_with_details(&record, &details)
        })
    };
    if let Err(reason) = admission {
        // No admission or no durable intent: do not spend. Keep the local
        // hits and say so.
        return Ok(full_text_floor(
            format!("the query embedding was not sent ({reason}); results are full-text only"),
            full_text,
            limit,
        ));
    }
    let started = Instant::now();
    match crate::docs_cache::embed::embed_texts_tracked(settings, key, &[query.to_string()]) {
        Ok((mut vectors, provider_usage)) => {
            let latency_ms = started.elapsed().as_millis() as u64;
            // Settle with what the provider reported. Cost stays unknown
            // (None) when no price is known, never zero; latency is
            // recorded even when the provider reports no tokens. A failed
            // settlement keeps the intent pending, degrades to the floor
            // and never resends.
            let sample = UsageSample {
                input_tokens: provider_usage.prompt_tokens.unwrap_or(0),
                latency_ms,
                ..UsageSample::default()
            };
            if let Err(err) = spend.controller.usage.finish_request(
                &usage_id,
                &sample,
                InferenceMeasurements {
                    requests: 1,
                    ..InferenceMeasurements::default()
                },
            ) {
                return Ok(accounting_warning(err, full_text, limit));
            }
            let query_vector = vectors.pop();
            let query_vector = query_vector.unwrap_or_default();
            let candidates = store.vectors_for_model(&settings.model_label(), library, version)?;
            let ranked = rank_vector_candidates(&query_vector, &candidates, VECTOR_FETCH_LIMIT);
            let fused = fuse_ranks(
                full_text.iter().map(|hit| hit.chunk_id),
                ranked.iter().copied(),
            );
            let by_chunk: HashMap<i64, RawHit> = full_text
                .into_iter()
                .map(|hit| (hit.chunk_id, hit))
                .collect();
            // A vector hit full text missed: show it with its own chunk
            // data, never a fabricated excerpt. One batched read covers all
            // of them instead of one query per hit.
            let selected: Vec<i64> = fused.iter().copied().take(limit).collect();
            let missing: Vec<i64> = selected
                .iter()
                .copied()
                .filter(|chunk_id| !by_chunk.contains_key(chunk_id))
                .collect();
            let chunk_hits = store.hits_for_chunks(&missing)?;
            let mut hits = Vec::with_capacity(selected.len());
            for chunk_id in selected {
                match by_chunk.get(&chunk_id) {
                    Some(hit) => hits.push(hit.clone()),
                    None => {
                        if let Some(hit) = chunk_hits.get(&chunk_id) {
                            hits.push(hit.clone());
                        }
                    }
                }
            }
            let (covered, total) =
                store.vector_coverage(&settings.model_label(), library, version)?;
            let coverage = (covered < total).then(|| {
                format!(
                    "vectors cover {covered} of {total} chunks for model {}; \
                     the rest are matched by full text only",
                    settings.model_label()
                )
            });
            Ok(SearchOutcome {
                mode: SearchMode::Hybrid,
                reason: None,
                coverage,
                hits,
            })
        }
        Err(failure) => {
            let latency_ms = started.elapsed().as_millis() as u64;
            // A rejected reply still counts as the attempt: settle it with
            // the usage the provider reported, at an unknown cost, never a
            // proven zero. A transport failure cannot prove no charge.
            let sample = UsageSample {
                input_tokens: failure.usage.prompt_tokens.unwrap_or(0),
                latency_ms,
                ..UsageSample::default()
            };
            if let Err(err) = spend.controller.usage.finish_request(
                &usage_id,
                &sample,
                InferenceMeasurements {
                    requests: 1,
                    errors: 1,
                    ..InferenceMeasurements::default()
                },
            ) {
                return Ok(accounting_warning(err, full_text, limit));
            }
            // The vector retrieval failed: fall back to the floor and say
            // why, with the safe category only. The provider's message can
            // echo the query, so it never reaches the diagnostic.
            Ok(full_text_floor(
                format!(
                    "embedding provider failed ({}); results are full-text only",
                    failure.category
                ),
                full_text,
                limit,
            ))
        }
    }
}

/// The honest full-text floor: the fallback always respects the caller's hit
/// limit, states its reason and never carries query text.
fn full_text_floor(
    reason: impl Into<String>,
    full_text: Vec<RawHit>,
    limit: usize,
) -> SearchOutcome {
    SearchOutcome {
        mode: SearchMode::FtsOnly,
        reason: Some(reason.into()),
        coverage: None,
        hits: full_text.into_iter().take(limit).collect(),
    }
}

/// A settlement that failed keeps its durable intent pending: the search
/// degrades to the honest full-text floor, names the accounting problem and
/// never resends the paid call.
fn accounting_warning(err: String, full_text: Vec<RawHit>, limit: usize) -> SearchOutcome {
    full_text_floor(
        format!(
            "query embedding accounting failed: {err}; the ledger row stays pending; results are full-text only"
        ),
        full_text,
        limit,
    )
}

/// Reciprocal rank fusion: each list contributes 1/(60 + rank) per hit,
/// sums fuse into one ranking, and ties break deterministically by chunk
/// id. Ranks are 1-based, as the design's constant assumes.
pub(crate) fn fuse_ranks(
    full_text: impl Iterator<Item = i64>,
    vectors: impl Iterator<Item = i64>,
) -> Vec<i64> {
    let mut scores: HashMap<i64, f64> = HashMap::new();
    for (rank, chunk_id) in full_text.enumerate() {
        *scores.entry(chunk_id).or_insert(0.0) += 1.0 / (RRF_RANK_CONSTANT + rank as f64 + 1.0);
    }
    for (rank, chunk_id) in vectors.enumerate() {
        *scores.entry(chunk_id).or_insert(0.0) += 1.0 / (RRF_RANK_CONSTANT + rank as f64 + 1.0);
    }
    let mut fused: Vec<(i64, f64)> = scores.into_iter().collect();
    fused.sort_by(|left, right| {
        right
            .1
            .partial_cmp(&left.1)
            .unwrap_or(Ordering::Equal)
            .then_with(|| left.0.cmp(&right.0))
    });
    fused.into_iter().map(|(chunk_id, _)| chunk_id).collect()
}

/// Rank vector candidates by cosine similarity to one query vector, best
/// first, at most `limit`. The result is identical to scoring every
/// candidate with `cosine_similarity` and sorting: a length mismatch never
/// matches and a zero-length side scores 0.0. The query norm is computed
/// once instead of once per candidate.
pub(crate) fn rank_vector_candidates(
    query: &[f32],
    candidates: &[(i64, Vec<f32>)],
    limit: usize,
) -> Vec<i64> {
    let mut left_norm = 0f64;
    for a in query {
        let a = *a as f64;
        left_norm += a * a;
    }
    let zero_query = left_norm <= 0.0;
    let left_norm = left_norm.sqrt();
    let mut scored: Vec<(f64, i64)> = candidates
        .iter()
        .map(|(chunk_id, vector)| {
            if vector.len() != query.len() {
                return (f64::NEG_INFINITY, *chunk_id);
            }
            if zero_query {
                return (0.0, *chunk_id);
            }
            let mut dot = 0f64;
            let mut right_norm = 0f64;
            for (a, b) in query.iter().zip(vector.iter()) {
                let (a, b) = (*a as f64, *b as f64);
                dot += a * b;
                right_norm += b * b;
            }
            if right_norm <= 0.0 {
                return (0.0, *chunk_id);
            }
            (dot / (left_norm * right_norm.sqrt()), *chunk_id)
        })
        .collect();
    scored.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(Ordering::Equal)
            .then_with(|| left.1.cmp(&right.1))
    });
    scored.truncate(limit);
    scored.into_iter().map(|(_, chunk_id)| chunk_id).collect()
}

/// Cosine similarity of two vectors. A length mismatch never matches.
#[cfg(test)]
pub(crate) fn cosine_similarity(left: &[f32], right: &[f32]) -> f64 {
    if left.len() != right.len() {
        return f64::NEG_INFINITY;
    }
    let mut dot = 0f64;
    let mut left_norm = 0f64;
    let mut right_norm = 0f64;
    for (a, b) in left.iter().zip(right.iter()) {
        let (a, b) = (*a as f64, *b as f64);
        dot += a * b;
        left_norm += a * a;
        right_norm += b * b;
    }
    if left_norm <= 0.0 || right_norm <= 0.0 {
        return 0.0;
    }
    dot / (left_norm.sqrt() * right_norm.sqrt())
}

/// Build one FTS5 MATCH expression from user text. Every word becomes a
/// quoted prefix term and all terms must match. Words with no searchable
/// characters are dropped; an empty query matches nothing and says so.
pub(crate) fn match_expression(query: &str) -> String {
    let mut terms: Vec<String> = Vec::new();
    for word in query.split_whitespace() {
        let cleaned: String = word
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if cleaned.is_empty() {
            continue;
        }
        if terms.len() == 32 {
            break;
        }
        terms.push(format!("\"{cleaned}\"*"));
    }
    terms.join(" AND ")
}

impl DocsStore {
    /// Full-text search for tests and internal callers: ranked hits with an
    /// explicit limit. The agent tools shape this into a bounded report.
    pub fn search(
        &self,
        query: &str,
        library: Option<&str>,
        version: Option<&str>,
        limit: usize,
    ) -> Result<Vec<RawHit>, String> {
        search_hits(self, query, library, version, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docs_cache::store::{CheckState, SourceKind, VersionOrigin, VersionState};

    #[test]
    fn a_query_with_no_searchable_words_matches_nothing() {
        assert!(match_expression("").is_empty());
        assert!(match_expression("!!! ??? ...").is_empty());
        assert_eq!(
            match_expression("offline mode"),
            "\"offline\"* AND \"mode\"*"
        );
    }

    #[test]
    fn search_reports_mode_and_reason_honestly() {
        let store = DocsStore::open_in_memory().unwrap();
        let library = store
            .add_library("honest", SourceKind::Local, "/nowhere")
            .unwrap();
        let version = store
            .ensure_version(
                library.id,
                "local",
                VersionState::Indexed,
                VersionOrigin::Manual,
            )
            .unwrap();
        store
            .store_page(
                version,
                "a.md",
                "text/markdown",
                "A",
                "# A\n\nThe fixture cache works offline.\n",
                None,
                None,
                CheckState::Ok,
            )
            .unwrap();
        let outcome = search(&store, "offline", None, None).unwrap();
        assert_eq!(outcome.mode, SearchMode::FtsOnly);
        assert!(outcome.reason.is_some());
        assert_eq!(outcome.hits.len(), 1);
        // A query with no words returns no hits, never a fake result.
        let outcome = search(&store, "???", None, None).unwrap();
        assert!(outcome.hits.is_empty());
    }

    #[test]
    fn a_locked_ledger_skips_the_paid_dispatch_and_keeps_the_hits() {
        // A paid dispatch needs a durable, attributed intent. When the
        // ledger cannot record it, the query is never sent and the local
        // full-text hits survive with the fallback stated.
        let dir = crate::controller::Controller::scratch("search-locked-ledger");
        let controller = crate::controller::Controller::open_fixture(&dir, 1).unwrap();
        let blocker = rusqlite::Connection::open(dir.join("usage.db")).unwrap();
        blocker
            .execute("BEGIN EXCLUSIVE", [])
            .expect("the blocker takes the write lock");
        let store = DocsStore::open_in_memory().unwrap();
        let library = store
            .add_library("locked", SourceKind::Local, "/nowhere")
            .unwrap();
        let version = store
            .ensure_version(
                library.id,
                "local",
                VersionState::Indexed,
                VersionOrigin::Manual,
            )
            .unwrap();
        store
            .store_page(
                version,
                "a.md",
                "text/markdown",
                "A",
                "# A\n\nThe fixture cache works offline.\n",
                None,
                None,
                CheckState::Ok,
            )
            .unwrap();
        let settings = EmbedSettings {
            provider: "dead".into(),
            base_url: "http://127.0.0.1:1".into(),
            model: "m".into(),
            secret_name: None,
            dim: 4,
            probed_at: Utc::now(),
        };
        let spend = RunSpend {
            controller: &controller,
            project: "locked-project",
            card: None,
            session: "locked-session",
            attempt: "locked-attempt",
            agent: "docs-cache",
            call_budget: None,
            details: UsageDetails::default(),
        };
        let outcome = search_hybrid(
            &store,
            "offline",
            None,
            None,
            &settings,
            None,
            Some(&spend),
            10,
        )
        .unwrap();
        assert_eq!(outcome.mode, SearchMode::FtsOnly);
        let reason = outcome.reason.expect("the fallback reason");
        assert!(
            reason.contains("was not sent"),
            "the skipped dispatch must be stated: {reason}"
        );
        assert_eq!(outcome.hits.len(), 1, "the local hits survive");
        drop(blocker);
    }

    #[test]
    fn fusion_keeps_both_lists_and_ranks_shared_hits_first() {
        // Chunk 1 appears in both retrievals, 2 only in full text, 3 only
        // in vectors. The shared hit must rank first; both others survive.
        let fused = fuse_ranks([1, 2].into_iter(), [1, 3].into_iter());
        assert_eq!(fused, vec![1, 2, 3]);
        // An empty list contributes nothing.
        let fused = fuse_ranks([].into_iter(), [7].into_iter());
        assert_eq!(fused, vec![7]);
        // Equal fusion scores break deterministically by chunk id: rank 1
        // of full text ties rank 1 of vectors.
        let fused = fuse_ranks([9].into_iter(), [4].into_iter());
        assert_eq!(fused, vec![4, 9]);
    }

    #[test]
    fn cosine_similarity_bounds_and_mismatches() {
        let unit = [0.6f32, 0.8];
        assert!((cosine_similarity(&unit, &unit) - 1.0).abs() < 1e-9);
        let orthogonal = [0.8f32, -0.6];
        assert!(cosine_similarity(&unit, &orthogonal).abs() < 1e-9);
        // A length mismatch never matches.
        assert_eq!(
            cosine_similarity(&unit, &[1.0, 0.0, 0.0]),
            f64::NEG_INFINITY
        );
        // A zero vector has no direction.
        assert_eq!(cosine_similarity(&[0.0, 0.0], &unit), 0.0);
    }
}
