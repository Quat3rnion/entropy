//! Search over the local documentation cache.
//!
//! Full-text search is the honest floor: it works with no network and no
//! provider. When an embedding provider is configured, search also runs a
//! vector retrieval and fuses both rankings with reciprocal rank fusion.
//! The mode, the reason, and any coverage gap are always stated.

use crate::docs_cache::store::{DocsStore, EmbedSettings, RawHit};
use std::cmp::Ordering;
use std::collections::HashMap;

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
pub(crate) fn search_hybrid(
    store: &DocsStore,
    query: &str,
    library: Option<&str>,
    version: Option<&str>,
    settings: &EmbedSettings,
    key: Option<&str>,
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
    let query_vector =
        match crate::docs_cache::embed::embed_texts(settings, key, &[query.to_string()]) {
            // The query embedding has no usage ledger to settle against;
            // the search path records no spend row.
            Ok((mut vectors, _usage)) => vectors.pop(),
            Err(err) => {
                // The vector retrieval failed: fall back to the floor and say
                // why, rather than pretending hybrid search ran.
                return Ok(SearchOutcome {
                    mode: SearchMode::FtsOnly,
                    reason: Some(format!(
                        "embedding provider failed: {err}; results are full-text only"
                    )),
                    coverage: None,
                    hits: full_text,
                });
            }
        };
    let query_vector = query_vector.unwrap_or_default();
    let candidates = store.vectors_for_model(&settings.model_label(), library, version)?;
    let mut scored: Vec<(f64, i64)> = candidates
        .iter()
        .map(|(chunk_id, vector)| (cosine_similarity(&query_vector, vector), *chunk_id))
        .collect();
    scored.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(Ordering::Equal)
            .then_with(|| left.1.cmp(&right.1))
    });
    scored.truncate(VECTOR_FETCH_LIMIT);
    let fused = fuse_ranks(
        full_text.iter().map(|hit| hit.chunk_id),
        scored.iter().map(|(_, chunk_id)| *chunk_id),
    );
    let by_chunk: HashMap<i64, RawHit> = full_text
        .into_iter()
        .map(|hit| (hit.chunk_id, hit))
        .collect();
    let mut hits = Vec::with_capacity(fused.len().min(limit));
    for chunk_id in fused.into_iter().take(limit) {
        match by_chunk.get(&chunk_id) {
            Some(hit) => hits.push(hit.clone()),
            None => {
                // A vector hit full text missed: show it with its own
                // chunk data, never a fabricated excerpt.
                if let Some(hit) = store.hit_for_chunk(chunk_id)? {
                    hits.push(hit);
                }
            }
        }
    }
    let (covered, total) = store.vector_coverage(&settings.model_label(), library, version)?;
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

/// Cosine similarity of two vectors. A length mismatch never matches.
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
fn match_expression(query: &str) -> String {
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
