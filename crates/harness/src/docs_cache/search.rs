//! Search over the local documentation cache.
//!
//! DC1 is full-text only: an FTS5 BM25 query with honest reporting. DC3 adds
//! the vector retrieval and the reciprocal rank fusion; the mode and
//! coverage statements this module already shape stay the contract.

use crate::docs_cache::store::{DocsStore, RawHit};

/// The full-text retrieval cap from the design: top 50 hits per query.
pub(crate) const FTS_FETCH_LIMIT: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchMode {
    /// Full-text search only. A valid, working mode; say so.
    FtsOnly,
}

impl SearchMode {
    pub fn key(self) -> &'static str {
        match self {
            Self::FtsOnly => "fts_only",
        }
    }
}

/// One search result with its honest mode and reason.
pub(crate) struct SearchOutcome {
    pub mode: SearchMode,
    /// Why the search runs in this mode, when the mode is limited.
    pub reason: Option<String>,
    /// Ranked hits, best first, at most `FTS_FETCH_LIMIT`.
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

/// The DC1 search: full-text only, with the reason stated.
pub(crate) fn search(
    store: &DocsStore,
    query: &str,
    library: Option<&str>,
    version: Option<&str>,
) -> Result<SearchOutcome, String> {
    Ok(SearchOutcome {
        mode: SearchMode::FtsOnly,
        reason: Some("no embedding provider is configured; results are full-text only".into()),
        hits: search_hits(store, query, library, version, FTS_FETCH_LIMIT)?,
    })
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
}
