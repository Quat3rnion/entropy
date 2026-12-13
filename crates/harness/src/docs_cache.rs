//! Local documentation cache. Agents ask for documentation once; the
//! controller stores a local copy and serves reads, including offline reads,
//! from it. Design: `docs/docs-cache-design.md` (card t_133241ca).
//!
//! The store is a separate SQLite database at `<state>/docs/docs.db`. The
//! chunker and indexer are pure code over text. Search is full-text unless
//! an embedding provider is configured, and then it fuses both retrievals.
//! The job model owns every network effect.

pub mod embed;
pub mod jobs;
pub mod store;
pub(crate) mod tools;

pub(crate) mod chunk;
pub(crate) mod fetch;
pub(crate) mod index;
pub(crate) mod search;

#[cfg(test)]
mod search_tests;

pub use jobs::{
    hold_docs_slots, page_effect_key, FetchConfig, HeldDocsSlots, Job, JobContext, JobKind,
    JobState,
};
pub use store::{
    CheckState, DocsStore, EmbedSettings, IndexReport, Library, PageRecord, SourceKind,
    SourceLimits, Version, VersionOrigin, VersionState,
};

/// Mask credential patterns and known stored secret values from text that is
/// about to reach a model. Doc text is untrusted data, and a secret found in
/// a doc must never appear in clear text.
pub(crate) fn mask_secrets(text: &str, known_values: Option<&[String]>) -> String {
    let mut out = crate::traces::TraceStore::redact(text);
    if let Some(values) = known_values {
        for value in values {
            if value.len() >= 8 && out.contains(value) {
                out = out.replace(value, "[redacted]");
            }
        }
    }
    out
}
