//! Bounded memory consolidation.
//!
//! The sweep mirrors OpenClaw's Light / REM / Deep phases without claiming to
//! be its model: Light stages recent, recall-worthy entries; REM groups them
//! into themes; Deep proposes consolidation and link actions. Preview is the
//! default, matching `openclaw memory promote`; `apply: true` writes the
//! proposals and stores exact preimages so an operator can restore them.

use crate::memory_graph::{
    DreamAction, DreamProposal, DreamRun, LinkKind, MemoryEntry, MemoryEvidence, MemoryFilter,
    MemoryGraphStore, MemoryKind, MemoryLink, MemoryScope, MemoryStatus,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq)]
pub struct DreamOptions {
    pub scope: Option<MemoryScope>,
    pub limit: usize,
    pub min_score: f64,
    pub min_recall: u64,
    pub max_age_days: i64,
    pub apply: bool,
}

impl Default for DreamOptions {
    fn default() -> Self {
        Self {
            scope: None,
            limit: 20,
            min_score: 0.75,
            min_recall: 2,
            max_age_days: 30,
            apply: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DreamReport {
    pub run_id: String,
    pub phase: String,
    pub candidates: Vec<String>,
    pub themes: usize,
    pub proposals: Vec<DreamProposal>,
    pub applied: bool,
    pub created: Vec<String>,
    pub preimages: Vec<MemoryEntry>,
    pub summary: String,
}

const STOPWORDS: &[&str] = &[
    "the", "and", "for", "that", "with", "this", "from", "have", "into", "your", "will", "about",
    "when", "should", "memory", "remember", "notes", "project", "agent",
];

fn tokens(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| word.len() >= 4 && !STOPWORDS.contains(word))
        .map(str::to_string)
        .collect()
}

// The entry limits of the memory store.
const MAX_TITLE_CHARS: usize = 60;
const MAX_BODY_CHARS: usize = 2000;
const MAX_QUOTE_CHARS: usize = 1000;
const MAX_SOURCES: usize = 32;
const MAX_TAGS: usize = 16;

fn prefix(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn recall_score(entry: &MemoryEntry) -> f64 {
    let age = (Utc::now() - entry.updated_at).num_days().max(0) as f64;
    let recency = 0.5_f64.powf(age / 14.0);
    let recall = (entry.access_count.min(10) as f64) / 10.0;
    0.35 * entry.salience + 0.25 * entry.confidence + 0.15 * recall + 0.25 * recency
}

/// The source ids, then the complete text of each source.
fn merged_body(candidates: &[MemoryEntry], indices: &[usize]) -> String {
    let ids: Vec<&str> = indices
        .iter()
        .map(|index| candidates[*index].id.as_str())
        .collect();
    let mut body = format!(
        "Consolidated from {} memories.\nSource ids: {}\n",
        indices.len(),
        ids.join(", ")
    );
    for index in indices {
        let source = &candidates[*index];
        body.push_str(&format!("- {}: {}\n", source.title, source.body));
    }
    body
}

/// Run one bounded sweep. The store is the only source of entries; the
/// consolidation body is a verbatim assembly of source text, never a model
/// invention.
pub fn sweep(store: &MemoryGraphStore, options: &DreamOptions) -> Result<DreamReport, String> {
    let filter = MemoryFilter {
        scope: options.scope.clone(),
        include_inactive: false,
        limit: 0,
        ..MemoryFilter::default()
    };
    let mut scored: Vec<(f64, MemoryEntry)> = store
        .list(&filter)
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|entry| {
            let age = (Utc::now() - entry.updated_at).num_days().max(0);
            age <= options.max_age_days
                && recall_score(entry) >= options.min_score
                && entry.access_count >= options.min_recall
        })
        .map(|entry| (recall_score(&entry), entry))
        .collect();
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.1.updated_at.cmp(&a.1.updated_at))
    });
    scored.truncate(options.limit.max(1));

    // Light: staged candidates are the scored entries themselves.
    let candidates: Vec<MemoryEntry> = scored.into_iter().map(|(_, entry)| entry).collect();
    let ids: Vec<String> = candidates.iter().map(|entry| entry.id.clone()).collect();

    // REM: union candidates that share at least two distinctive tokens.
    let token_sets: Vec<std::collections::HashSet<String>> = candidates
        .iter()
        .map(|entry| {
            tokens(&format!("{} {}", entry.title, entry.body))
                .into_iter()
                .collect()
        })
        .collect();
    let mut parent: Vec<usize> = (0..candidates.len()).collect();
    fn root(parent: &mut [usize], mut index: usize) -> usize {
        while parent[index] != index {
            let next = parent[index];
            parent[index] = parent[next];
            index = parent[index];
        }
        index
    }
    for left in 0..candidates.len() {
        for right in (left + 1)..candidates.len() {
            let shared = token_sets[left]
                .intersection(&token_sets[right])
                .filter(|token| token.len() >= 4)
                .count();
            // Only merge entries that live in the exact same scope, so a
            // consolidation never gathers evidence across projects or from
            // global scope and never supersedes an entry outside its scope.
            if shared >= 2 && candidates[left].scope == candidates[right].scope {
                let a = root(&mut parent, left);
                let b = root(&mut parent, right);
                if a != b {
                    parent[b] = a;
                }
            }
        }
    }
    let mut clusters: std::collections::HashMap<usize, Vec<usize>> =
        std::collections::HashMap::new();
    for index in 0..candidates.len() {
        clusters
            .entry(root(&mut parent, index))
            .or_default()
            .push(index);
    }
    let mut themes: Vec<Vec<usize>> = clusters
        .into_values()
        .filter(|indices| indices.len() >= 2)
        .collect();
    themes.sort_by_key(|indices| std::cmp::Reverse(indices.len()));
    themes.truncate(6);
    // An entry holds a limited amount of evidence. A larger theme keeps its
    // best sources; the other entries stay active.
    for theme in &mut themes {
        theme.truncate(MAX_SOURCES);
    }

    let mut proposals = Vec::new();
    for (theme_index, indices) in themes.iter().enumerate() {
        // A source joins only when the complete text still fits. The others
        // stay active, so that no text is lost.
        let mut fitted: Vec<usize> = Vec::new();
        for &index in indices {
            fitted.push(index);
            if merged_body(&candidates, &fitted).chars().count() > MAX_BODY_CHARS {
                fitted.pop();
            }
        }
        if fitted.len() < 2 {
            continue;
        }
        let sources: Vec<&MemoryEntry> = fitted.iter().map(|index| &candidates[*index]).collect();
        let source_ids: Vec<String> = sources.iter().map(|entry| entry.id.clone()).collect();
        let already = store
            .list(&filter)
            .map_err(|e| e.to_string())?
            .iter()
            .any(|entry| {
                entry.source.starts_with("dream:")
                    && source_ids.iter().all(|id| entry.body.contains(id))
            });
        if already {
            continue;
        }
        let body = merged_body(&candidates, &fitted);
        let label = token_sets[fitted[0]]
            .iter()
            .find(|token| {
                themes.iter().enumerate().any(|(other, group)| {
                    other != theme_index
                        && group
                            .iter()
                            .any(|index| token_sets[*index].contains(*token))
                })
            })
            .cloned()
            .unwrap_or_else(|| sources[0].title.chars().take(40).collect());
        proposals.push(DreamProposal {
            id: format!("dp-{}-{}", theme_index, Uuid::new_v4()),
            action: DreamAction::Consolidate {
                sources: source_ids.clone(),
                title: prefix(&format!("Dream: {label}"), MAX_TITLE_CHARS),
                body,
            },
            score: sources
                .iter()
                .map(|entry| recall_score(entry))
                .fold(0.0, f64::max),
            reason: format!(
                "{} related entries share durable recall signals",
                sources.len()
            ),
            sources: source_ids,
        });
    }

    // REM links between distinct themes that still share distinctive tokens.
    for left in 0..themes.len() {
        for right in (left + 1)..themes.len() {
            let shared = themes[left]
                .iter()
                .flat_map(|index| token_sets[*index].iter())
                .filter(|token| {
                    themes[right]
                        .iter()
                        .any(|index| token_sets[*index].contains(*token))
                })
                .count();
            if shared >= 2
                && candidates[themes[left][0]].scope == candidates[themes[right][0]].scope
            {
                proposals.push(DreamProposal {
                    id: format!("dl-{}-{right}", Uuid::new_v4()),
                    action: DreamAction::Link {
                        from: candidates[themes[left][0]].id.clone(),
                        to: candidates[themes[right][0]].id.clone(),
                        kind: LinkKind::RelatesTo,
                    },
                    score: 0.6,
                    reason: format!("themes share {shared} distinctive tokens"),
                    sources: vec![
                        candidates[themes[left][0]].id.clone(),
                        candidates[themes[right][0]].id.clone(),
                    ],
                });
            }
        }
    }

    let run_id = format!("dream-{}", Uuid::new_v4());
    let mut created = Vec::new();
    let mut preimages = Vec::new();
    // After the first write nothing returns early: the run record holds the
    // preimages that a restore needs.
    let mut failed = Vec::new();
    if options.apply {
        for proposal in &proposals {
            match &proposal.action {
                DreamAction::Consolidate {
                    sources,
                    title,
                    body,
                } => {
                    let source_entries: Vec<MemoryEntry> = sources
                        .iter()
                        .filter_map(|id| store.get(id).ok().flatten())
                        .collect();
                    if source_entries.is_empty() {
                        continue;
                    }
                    let now = Utc::now();
                    let mut tags: Vec<String> = source_entries
                        .iter()
                        .flat_map(|entry| entry.tags.clone())
                        .collect();
                    tags.sort();
                    tags.dedup();
                    tags.truncate(MAX_TAGS);
                    let salience = source_entries
                        .iter()
                        .map(|entry| entry.salience)
                        .fold(0.0, f64::max);
                    let confidence = source_entries
                        .iter()
                        .map(|entry| entry.confidence)
                        .fold(0.0, f64::max);
                    let mut entry = MemoryEntry {
                        id: String::new(),
                        title: title.clone(),
                        body: body.clone(),
                        kind: MemoryKind::Experience,
                        scope: source_entries[0].scope.clone(),
                        tags,
                        source: format!("dream:{run_id}"),
                        evidence: source_entries
                            .iter()
                            .map(|source| MemoryEvidence {
                                quote: prefix(&source.body, MAX_QUOTE_CHARS),
                                source: source.id.clone(),
                            })
                            .collect(),
                        salience,
                        confidence,
                        status: MemoryStatus::Active,
                        superseded_by: None,
                        pinned: false,
                        access_count: 0,
                        created_at: now,
                        updated_at: now,
                        last_accessed: None,
                    };
                    let saved = match store.upsert(&entry) {
                        Ok(saved) => saved,
                        Err(err) => {
                            failed.push(format!("{title}: {err}"));
                            continue;
                        }
                    };
                    entry.id = saved.id.clone();
                    created.push(saved.id.clone());
                    for source in &source_entries {
                        let link = MemoryLink {
                            from: saved.id.clone(),
                            to: source.id.clone(),
                            kind: LinkKind::DerivesFrom,
                            weight: 0.8,
                            note: "dream consolidation".to_string(),
                            created_at: now,
                        };
                        if let Err(err) = store.link(&link) {
                            failed.push(format!("link to {}: {err}", source.id));
                        }
                        let mut preimage = source.clone();
                        preimages.push(preimage.clone());
                        preimage.status = MemoryStatus::Superseded;
                        preimage.superseded_by = Some(saved.id.clone());
                        if let Err(err) = store.upsert(&preimage) {
                            failed.push(format!("supersede {}: {err}", source.id));
                        }
                    }
                }
                DreamAction::Link { from, to, kind } => {
                    let link = MemoryLink {
                        from: from.clone(),
                        to: to.clone(),
                        kind: *kind,
                        weight: 0.6,
                        note: "dream theme link".to_string(),
                        created_at: Utc::now(),
                    };
                    if let Err(err) = store.link(&link) {
                        failed.push(format!("link {from} to {to}: {err}"));
                    }
                }
                DreamAction::Supersede { .. } => {}
            }
        }
    }

    let mut summary = format!(
        "Light staged {} candidates; REM found {} themes and {} proposals; Deep {} {} entries.",
        candidates.len(),
        themes.len(),
        proposals.len(),
        if options.apply {
            "applied"
        } else {
            "previewed"
        },
        created.len()
    );
    if !failed.is_empty() {
        summary.push_str(&format!(" Failed writes: {}.", failed.join("; ")));
    }
    let scope = options.scope.clone().unwrap_or(MemoryScope::Global);
    let run = DreamRun {
        id: run_id.clone(),
        scope,
        phase: "full".to_string(),
        sources: ids.clone(),
        created: created.clone(),
        proposals: proposals.clone(),
        preimages: preimages.clone(),
        applied: options.apply,
        summary: summary.clone(),
        created_at: Utc::now(),
    };
    store.record_dream(&run).map_err(|e| e.to_string())?;

    Ok(DreamReport {
        run_id,
        phase: "full".to_string(),
        candidates: ids,
        themes: themes.len(),
        proposals,
        applied: options.apply,
        created,
        preimages,
        summary,
    })
}
