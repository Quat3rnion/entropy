//! Linked agent memory. Entries carry provenance and confidence, and typed
//! links form a graph that can be traversed into chains. Recall ranks only
//! active entries and records access; nothing here calls a model or invents
//! content.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
#[path = "storage/memory_graph.rs"]
mod adapter;
#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
use adapter::SurrealStorage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryKind {
    Fact,
    Preference,
    Reference,
    Decision,
    Experience,
    Opinion,
    Commitment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum MemoryScope {
    Global,
    Project { id: String },
    Agent { id: String },
    Session { id: String },
}

impl MemoryScope {
    fn parts(&self) -> (&'static str, Option<&str>) {
        match self {
            Self::Global => ("global", None),
            Self::Project { id } => ("project", Some(id)),
            Self::Agent { id } => ("agent", Some(id)),
            Self::Session { id } => ("session", Some(id)),
        }
    }

    pub fn matches(&self, filter: &MemoryScope) -> bool {
        match (self, filter) {
            (Self::Global, Self::Global) => true,
            (Self::Project { id: a }, Self::Project { id: b }) => a == b,
            (Self::Agent { id: a }, Self::Agent { id: b }) => a == b,
            (Self::Session { id: a }, Self::Session { id: b }) => a == b,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryStatus {
    Active,
    Superseded,
    Retracted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEvidence {
    pub quote: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: String,
    pub title: String,
    pub body: String,
    pub kind: MemoryKind,
    pub scope: MemoryScope,
    pub tags: Vec<String>,
    /// Where this was learned from, such as `session:...` or `card:...`.
    pub source: String,
    pub evidence: Vec<MemoryEvidence>,
    /// Usefulness for unrelated future work, from 0 to 1.
    pub salience: f64,
    /// How strongly the claim is held, from 0 to 1.
    pub confidence: f64,
    pub status: MemoryStatus,
    pub superseded_by: Option<String>,
    pub pinned: bool,
    pub access_count: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_accessed: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    RelatesTo,
    Supports,
    Contradicts,
    DerivesFrom,
    DependsOn,
    Precedes,
    Supersedes,
    Duplicates,
}

impl LinkKind {
    /// Relations that form a forward memory chain.
    pub fn is_chain(self) -> bool {
        matches!(
            self,
            Self::RelatesTo | Self::Supports | Self::DerivesFrom | Self::Precedes
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryLink {
    pub from: String,
    pub to: String,
    pub kind: LinkKind,
    /// Strength from 0 to 1.
    pub weight: f64,
    pub note: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryGraph {
    pub nodes: Vec<MemoryEntry>,
    pub edges: Vec<MemoryLink>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecallHit {
    pub entry: MemoryEntry,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryChain {
    pub entries: Vec<MemoryEntry>,
    pub links: Vec<MemoryLink>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryExplanation {
    pub entry: MemoryEntry,
    pub incoming: Vec<MemoryLink>,
    pub outgoing: Vec<MemoryLink>,
    pub supersession: Vec<MemoryEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum DreamAction {
    Link {
        from: String,
        to: String,
        kind: LinkKind,
    },
    Consolidate {
        sources: Vec<String>,
        title: String,
        body: String,
    },
    Supersede {
        old: Vec<String>,
        by: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DreamProposal {
    pub id: String,
    pub action: DreamAction,
    pub score: f64,
    pub reason: String,
    pub sources: Vec<String>,
}

/// Audit record for one bounded consolidation pass. Preimages preserve the
/// exact entries that an applied pass changed, so an operator can restore them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DreamRun {
    pub id: String,
    pub scope: MemoryScope,
    pub phase: String,
    pub sources: Vec<String>,
    pub created: Vec<String>,
    pub proposals: Vec<DreamProposal>,
    pub preimages: Vec<MemoryEntry>,
    pub applied: bool,
    pub summary: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryStats {
    pub total: usize,
    pub active: usize,
    pub retracted: usize,
    pub superseded: usize,
    pub links: usize,
    pub by_kind: std::collections::BTreeMap<String, usize>,
    pub by_scope: std::collections::BTreeMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryError {
    Invalid(String),
    NotFound(String),
    /// The stored entry changed after the caller read it.
    Changed(String),
    Io(String),
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(msg) => write!(f, "invalid memory: {msg}"),
            Self::NotFound(id) => write!(f, "no memory {id}"),
            Self::Changed(id) => write!(f, "memory {id} changed after it was read"),
            Self::Io(msg) => write!(f, "memory error: {msg}"),
        }
    }
}
impl std::error::Error for MemoryError {}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MemoryFilter {
    pub scope: Option<MemoryScope>,
    pub kind: Option<MemoryKind>,
    pub tag: Option<String>,
    pub include_inactive: bool,
    pub limit: usize,
}

crate::store_facade::store_facade! {
MemoryGraphStore(MemoryGraphStorage, SqliteMemoryGraphStore) -> MemoryError;
    [in_memory open_in_memory;]
    /// Create or update an entry. Existing provenance counters and creation
    /// time are preserved so a recall history is not rewritten by an edit.
    pub fn upsert(&self, entry: &MemoryEntry) -> Result<MemoryEntry, MemoryError>;
    /// Update an entry only if it still has this update time. A deleted entry
    /// is not created again.
    pub fn replace(
        &self,
        entry: &MemoryEntry,
        expected_updated_at: DateTime<Utc>,
    ) -> Result<MemoryEntry, MemoryError>;
    pub fn get(&self, id: &str) -> Result<Option<MemoryEntry>, MemoryError>;
    /// List entries matching a filter, newest first.
    pub fn list(&self, filter: &MemoryFilter) -> Result<Vec<MemoryEntry>, MemoryError>;
    pub fn touch(&self, id: &str) -> Result<(), MemoryError>;
    /// Record access for several entries in one transaction. Missing entries
    /// are skipped; each existing entry counts exactly one more access.
    pub fn touch_many(&self, ids: &[String]) -> Result<(), MemoryError>;
    pub fn delete(&self, id: &str) -> Result<(), MemoryError>;
    /// Add or strengthen a typed link. Both endpoints must exist.
    pub fn link(&self, link: &MemoryLink) -> Result<MemoryLink, MemoryError>;
    pub fn unlink(&self, from: &str, to: &str, kind: LinkKind) -> Result<(), MemoryError>;
    pub fn links(&self, id: &str, direction: LinkDirection) -> Result<Vec<MemoryLink>, MemoryError>;
    fn read_links(&self) -> Result<Vec<MemoryLink>, MemoryError>;
    pub fn record_dream(&self, run: &DreamRun) -> Result<(), MemoryError>;
    pub fn dreams(&self, limit: usize) -> Result<Vec<DreamRun>, MemoryError>;
    fn count_links(&self) -> Result<usize, MemoryError>;
}

impl MemoryGraphStore {
    pub fn retract(&self, id: &str) -> Result<(), MemoryError> {
        let Some(mut entry) = self.get(id)? else {
            return Err(MemoryError::NotFound(id.to_string()));
        };
        entry.status = MemoryStatus::Retracted;
        self.upsert(&entry)?;
        Ok(())
    }

    pub fn graph(&self, filter: &MemoryFilter) -> Result<MemoryGraph, MemoryError> {
        let nodes = self.list(filter)?;
        let ids: HashSet<String> = nodes.iter().map(|entry| entry.id.clone()).collect();
        let edges = self
            .read_links()?
            .into_iter()
            .filter(|link| ids.contains(&link.from) && ids.contains(&link.to))
            .collect();
        Ok(MemoryGraph { nodes, edges })
    }

    /// Rank active entries by query-token overlap, then salience, confidence,
    /// pinning, access and recency. Returned entries are touched.
    pub fn recall(
        &self,
        query: &str,
        filter: &MemoryFilter,
    ) -> Result<Vec<RecallHit>, MemoryError> {
        self.recall_where(query, filter, |_| true)
    }

    /// Recall from several scopes with one ranking and one limit.
    pub(crate) fn recall_where(
        &self,
        query: &str,
        filter: &MemoryFilter,
        eligible: impl Fn(&MemoryScope) -> bool,
    ) -> Result<Vec<RecallHit>, MemoryError> {
        let tokens: Vec<String> = query
            .to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|token| token.len() >= 2)
            .map(str::to_string)
            .collect();
        let mut filter = filter.clone();
        filter.include_inactive = false;
        // Rank every candidate first, then apply the result limit. Listing with
        // a limit would drop older matches before they are ever scored.
        let result_limit = if filter.limit == 0 { 8 } else { filter.limit };
        filter.limit = 0;
        let token_set: HashSet<&str> = tokens.iter().map(String::as_str).collect();
        let matches_query = |entry: &MemoryEntry| -> bool {
            if tokens.is_empty() {
                return true;
            }
            let has_token = |text: &str| {
                text.to_ascii_lowercase()
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .filter(|word| word.len() >= 2)
                    .any(|word| token_set.contains(word))
            };
            has_token(&entry.title)
                || has_token(&entry.body)
                || entry
                    .tags
                    .iter()
                    .any(|tag| token_set.contains(tag.to_ascii_lowercase().as_str()))
        };
        let mut hits: Vec<RecallHit> = self
            .list(&filter)?
            .into_iter()
            .filter(|entry| eligible(&entry.scope) && matches_query(entry))
            .map(|entry| {
                let haystack = format!(
                    "{} {} {}",
                    entry.title.to_ascii_lowercase(),
                    entry.body.to_ascii_lowercase(),
                    entry.tags.join(" ").to_ascii_lowercase()
                );
                let overlap = if tokens.is_empty() {
                    0.0
                } else {
                    tokens
                        .iter()
                        .filter(|token| haystack.contains(token.as_str()))
                        .count() as f64
                        / tokens.len() as f64
                };
                let exact = if !query.trim().is_empty()
                    && haystack.contains(&query.trim().to_ascii_lowercase())
                {
                    0.2
                } else {
                    0.0
                };
                let pin = if entry.pinned { 0.2 } else { 0.0 };
                let access = (entry.access_count as f64).min(20.0) / 100.0;
                let age_days = (Utc::now() - entry.updated_at).num_days().max(0) as f64;
                let freshness = (1.0 / (1.0 + age_days / 30.0)) * 0.1;
                let score = overlap
                    + exact
                    + pin
                    + access
                    + freshness
                    + entry.salience * 0.2
                    + entry.confidence * 0.1;
                RecallHit { entry, score }
            })
            .collect();
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.entry.updated_at.cmp(&a.entry.updated_at))
        });
        hits.truncate(result_limit);
        // One transaction for all access records: the same per-hit accounting
        // with a single commit instead of one per hit.
        let touched: Vec<String> = hits.iter().map(|hit| hit.entry.id.clone()).collect();
        let _ = self.touch_many(&touched);
        Ok(hits)
    }

    /// Follow chain-forming links from one entry. A target finds the shortest
    /// path; without one, traversal is bounded by depth and node count.
    pub fn chain(
        &self,
        from: &str,
        to: Option<&str>,
        max_depth: usize,
        max_nodes: usize,
    ) -> Result<MemoryChain, MemoryError> {
        if self.get(from)?.is_none() {
            return Err(MemoryError::NotFound(from.to_string()));
        }
        if let Some(target) = to {
            if self.get(target)?.is_none() {
                return Err(MemoryError::NotFound(target.to_string()));
            }
        }
        // Chain traversal follows only chain-forming links. Links are few and
        // the store is local, so loading them once is cheap and avoids holding
        // a database borrow across the traversal.
        let mut adjacency: std::collections::HashMap<String, Vec<MemoryLink>> =
            std::collections::HashMap::new();
        let all_links = self.read_links()?;
        for link in all_links {
            if !link.kind.is_chain() {
                continue;
            }
            adjacency
                .entry(link.from.clone())
                .or_default()
                .push(link.clone());
            adjacency.entry(link.to.clone()).or_default().push(link);
        }

        let mut visited = HashSet::new();
        visited.insert(from.to_string());
        let mut queue: VecDeque<(String, usize, Vec<String>, Vec<MemoryLink>)> = VecDeque::new();
        queue.push_back((from.to_string(), 0, vec![from.to_string()], Vec::new()));
        let mut best: Option<(Vec<String>, Vec<MemoryLink>)> = None;
        let mut order: Vec<String> = Vec::new();
        while let Some((current, depth, path, links)) = queue.pop_front() {
            if to.is_some() && current == *to.unwrap() {
                best = Some((path, links));
                break;
            }
            if order.len() >= max_nodes {
                break;
            }
            if current != from && !order.contains(&current) {
                order.push(current.clone());
            }
            if depth >= max_depth {
                continue;
            }
            let mut next: Vec<MemoryLink> = adjacency
                .get(&current)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|link| {
                    !link.kind.is_chain() || {
                        let neighbor = if link.from == current {
                            &link.to
                        } else {
                            &link.from
                        };
                        !path.contains(neighbor)
                    }
                })
                .collect();
            next.sort_by(|a, b| {
                b.weight
                    .partial_cmp(&a.weight)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            for link in next {
                let neighbor = if link.from == current {
                    link.to.clone()
                } else {
                    link.from.clone()
                };
                if visited.contains(&neighbor) && to.is_some() {
                    continue;
                }
                visited.insert(neighbor.clone());
                let mut path = path.clone();
                path.push(neighbor.clone());
                let mut links = links.clone();
                links.push(link);
                queue.push_back((neighbor, depth + 1, path, links));
            }
        }
        let ids = match best {
            Some((path, links)) => {
                let mut entries = Vec::new();
                for id in path {
                    if let Some(entry) = self.get(&id)? {
                        entries.push(entry);
                    }
                }
                return Ok(MemoryChain { entries, links });
            }
            None => {
                let mut ids = vec![from.to_string()];
                ids.extend(order);
                ids
            }
        };
        let mut entries = Vec::new();
        for id in ids {
            if let Some(entry) = self.get(&id)? {
                entries.push(entry);
            }
        }
        let ids: HashSet<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
        let links = self
            .links(from, LinkDirection::Both)?
            .into_iter()
            .filter(|link| ids.contains(link.from.as_str()) && ids.contains(link.to.as_str()))
            .collect();
        Ok(MemoryChain { entries, links })
    }

    pub fn explain(&self, id: &str) -> Result<MemoryExplanation, MemoryError> {
        let entry = self
            .get(id)?
            .ok_or_else(|| MemoryError::NotFound(id.to_string()))?;
        let mut supersession = Vec::new();
        let mut current = entry.superseded_by.clone();
        while let Some(next) = current {
            let Some(other) = self.get(&next)? else { break };
            if other.id == entry.id
                || supersession
                    .iter()
                    .any(|item: &MemoryEntry| item.id == other.id)
            {
                break;
            }
            current = other.superseded_by.clone();
            supersession.push(other);
        }
        Ok(MemoryExplanation {
            entry,
            incoming: self.links(id, LinkDirection::Incoming)?,
            outgoing: self.links(id, LinkDirection::Outgoing)?,
            supersession,
        })
    }

    pub fn stats(&self) -> Result<MemoryStats, MemoryError> {
        let entries = self.list(&MemoryFilter {
            include_inactive: true,
            limit: 0,
            ..MemoryFilter::default()
        })?;
        let mut by_kind = std::collections::BTreeMap::new();
        let mut by_scope = std::collections::BTreeMap::new();
        let mut active = 0;
        let mut retracted = 0;
        let mut superseded = 0;
        for entry in &entries {
            match entry.status {
                MemoryStatus::Active => active += 1,
                MemoryStatus::Retracted => retracted += 1,
                MemoryStatus::Superseded => superseded += 1,
            }
            let kind = serde_json::to_value(entry.kind)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            *by_kind.entry(kind).or_insert(0) += 1;
            *by_scope
                .entry(entry.scope.parts().0.to_string())
                .or_insert(0) += 1;
        }
        Ok(MemoryStats {
            total: entries.len(),
            active,
            retracted,
            superseded,
            links: self.count_links()?,
            by_kind,
            by_scope,
        })
    }
}

#[derive(Debug)]
struct SqliteMemoryGraphStore {
    conn: Mutex<Connection>,
}

impl SqliteMemoryGraphStore {
    fn open_in_memory() -> Result<Self, MemoryError> {
        Self::open(Path::new(":memory:"))
    }

    fn open(path: &Path) -> Result<Self, MemoryError> {
        let conn = Connection::open(path).map_err(|e| MemoryError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS memory_entries (
                 id TEXT PRIMARY KEY, kind TEXT NOT NULL, scope_kind TEXT NOT NULL,
                 scope_id TEXT, status TEXT NOT NULL, title TEXT NOT NULL,
                 salience REAL NOT NULL, updated_at TEXT NOT NULL, data TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS memory_entries_scope ON memory_entries (scope_kind, scope_id);
             CREATE TABLE IF NOT EXISTS memory_links (
                 from_id TEXT NOT NULL, to_id TEXT NOT NULL, kind TEXT NOT NULL,
                 weight REAL NOT NULL, note TEXT NOT NULL, created_at TEXT NOT NULL,
                 PRIMARY KEY (from_id, to_id, kind)
             );
             CREATE INDEX IF NOT EXISTS memory_links_from ON memory_links (from_id);
             CREATE INDEX IF NOT EXISTS memory_links_to ON memory_links (to_id);
             CREATE TABLE IF NOT EXISTS dream_runs (
                 id TEXT PRIMARY KEY, scope TEXT NOT NULL, phase TEXT NOT NULL,
                 sources TEXT NOT NULL, created TEXT NOT NULL, proposals TEXT NOT NULL,
                 preimages TEXT NOT NULL, applied INTEGER NOT NULL,
                 summary TEXT NOT NULL, created_at TEXT NOT NULL
             );",
        )
        .map_err(|e| MemoryError::Io(e.to_string()))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, MemoryError> {
        self.conn
            .lock()
            .map_err(|e| MemoryError::Io(format!("lock: {e}")))
    }

    fn validate(entry: &MemoryEntry) -> Result<(), MemoryError> {
        let title = entry.title.trim();
        if title.is_empty() || title.chars().count() > 60 {
            return Err(MemoryError::Invalid(
                "title must be 1 to 60 characters".to_string(),
            ));
        }
        if title.chars().any(char::is_control) {
            return Err(MemoryError::Invalid("title has control characters".into()));
        }
        if entry.body.trim().is_empty() || entry.body.chars().count() > 2000 {
            return Err(MemoryError::Invalid(
                "body must be 1 to 2000 characters".to_string(),
            ));
        }
        if !(0.0..=1.0).contains(&entry.salience)
            || !(0.0..=1.0).contains(&entry.confidence)
            || !entry.salience.is_finite()
            || !entry.confidence.is_finite()
        {
            return Err(MemoryError::Invalid(
                "salience and confidence must be between 0 and 1".into(),
            ));
        }
        if entry.tags.len() > 16
            || entry
                .tags
                .iter()
                .any(|tag| tag.trim().is_empty() || tag.chars().count() > 32)
        {
            return Err(MemoryError::Invalid("invalid tag".to_string()));
        }
        let (_, scope_id) = entry.scope.parts();
        if scope_id.is_some_and(|id| id.trim().is_empty()) {
            return Err(MemoryError::Invalid("scope id is required".to_string()));
        }
        if entry.source.chars().count() > 200
            || entry.evidence.len() > 32
            || entry
                .evidence
                .iter()
                .any(|item| item.quote.chars().count() > 1000 || item.source.chars().count() > 200)
        {
            return Err(MemoryError::Invalid("provenance is too long".to_string()));
        }
        Ok(())
    }

    fn upsert(&self, entry: &MemoryEntry) -> Result<MemoryEntry, MemoryError> {
        self.save(entry, None)
    }

    fn replace(
        &self,
        entry: &MemoryEntry,
        expected_updated_at: DateTime<Utc>,
    ) -> Result<MemoryEntry, MemoryError> {
        self.save(entry, Some(expected_updated_at))
    }

    fn check_expected(
        id: &str,
        old: Option<&MemoryEntry>,
        expected: Option<DateTime<Utc>>,
    ) -> Result<(), MemoryError> {
        match (expected, old) {
            (Some(_), None) => Err(MemoryError::NotFound(id.into())),
            (Some(at), Some(old)) if old.updated_at != at => Err(MemoryError::Changed(id.into())),
            _ => Ok(()),
        }
    }

    fn save(
        &self,
        entry: &MemoryEntry,
        expected: Option<DateTime<Utc>>,
    ) -> Result<MemoryEntry, MemoryError> {
        Self::validate(entry)?;
        let mut stored = entry.clone();
        stored.title = entry.title.trim().to_string();
        if stored.id.trim().is_empty() {
            stored.id = format!("mem-{}", Uuid::new_v4());
        }
        // Reserve the writer before reading, so that no write can come between
        // the check of the old row and the new row.
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| MemoryError::Io(e.to_string()))?;
        let old = tx
            .query_row(
                "SELECT data FROM memory_entries WHERE id = ?1",
                params![stored.id],
                Self::parse,
            )
            .optional()
            .map_err(|e| MemoryError::Io(e.to_string()))?;
        Self::check_expected(&stored.id, old.as_ref(), expected)?;
        if let Some(old) = old {
            stored.created_at = old.created_at;
            stored.access_count = old.access_count;
            stored.last_accessed = old.last_accessed;
        }
        stored.updated_at = Utc::now();
        let (scope_kind, scope_id) = stored.scope.parts();
        let data = serde_json::to_string(&stored).map_err(|e| MemoryError::Io(e.to_string()))?;
        let status = match stored.status {
            MemoryStatus::Active => "active",
            MemoryStatus::Superseded => "superseded",
            MemoryStatus::Retracted => "retracted",
        };
        let kind = serde_json::to_value(stored.kind)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_else(|| "fact".to_string());
        tx.execute(
            "INSERT INTO memory_entries (id, kind, scope_kind, scope_id, status, title, salience, updated_at, data)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET kind=excluded.kind, scope_kind=excluded.scope_kind,
               scope_id=excluded.scope_id, status=excluded.status, title=excluded.title,
               salience=excluded.salience, updated_at=excluded.updated_at, data=excluded.data",
            params![
                stored.id,
                kind,
                scope_kind,
                scope_id,
                status,
                stored.title,
                stored.salience,
                stored.updated_at.to_rfc3339(),
                data
            ],
        )
        .map_err(|e| MemoryError::Io(e.to_string()))?;
        tx.commit().map_err(|e| MemoryError::Io(e.to_string()))?;
        Ok(stored)
    }

    fn parse(row: &rusqlite::Row<'_>) -> Result<MemoryEntry, rusqlite::Error> {
        let data: String = row.get(0)?;
        serde_json::from_str(&data).map_err(|_| rusqlite::Error::InvalidQuery)
    }

    fn get(&self, id: &str) -> Result<Option<MemoryEntry>, MemoryError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT data FROM memory_entries WHERE id = ?1",
            params![id],
            Self::parse,
        )
        .optional()
        .map_err(|e| MemoryError::Io(e.to_string()))
    }

    fn list(&self, filter: &MemoryFilter) -> Result<Vec<MemoryEntry>, MemoryError> {
        let conn = self.lock()?;
        // Push the status, scope and kind predicates into SQL so rows the
        // filter rejects are never parsed. The Rust checks below remain the
        // authoritative semantics; tag matching needs the parsed document.
        let (scope_kind, scope_id) = match filter.scope.as_ref() {
            Some(scope) => {
                let (kind, id) = scope.parts();
                (Some(kind), id)
            }
            None => (None, None),
        };
        let mut stmt = conn
            .prepare(
                "SELECT data FROM memory_entries
                 WHERE (?1 = 0 OR status = 'active')
                   AND (?2 IS NULL OR (scope_kind = ?2 AND scope_id IS ?3))
                   AND (?4 IS NULL OR kind = ?4)
                 ORDER BY updated_at DESC, id",
            )
            .map_err(|e| MemoryError::Io(e.to_string()))?;
        let kind = filter.kind.and_then(|k| {
            serde_json::to_value(k)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
        });
        let rows = stmt
            .query_map(
                params![
                    !filter.include_inactive as i64,
                    scope_kind,
                    scope_id,
                    kind.as_deref(),
                ],
                Self::parse,
            )
            .map_err(|e| MemoryError::Io(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            let entry = row.map_err(|e| MemoryError::Io(e.to_string()))?;
            if !filter.include_inactive && entry.status != MemoryStatus::Active {
                continue;
            }
            if filter
                .scope
                .as_ref()
                .is_some_and(|scope| !entry.scope.matches(scope))
            {
                continue;
            }
            if filter.kind.is_some_and(|kind| entry.kind != kind) {
                continue;
            }
            if filter
                .tag
                .as_ref()
                .is_some_and(|tag| !entry.tags.iter().any(|value| value == tag))
            {
                continue;
            }
            out.push(entry);
            if filter.limit > 0 && out.len() >= filter.limit {
                break;
            }
        }
        Ok(out)
    }

    fn touch(&self, id: &str) -> Result<(), MemoryError> {
        // Reserve the writer before reading so another connection cannot
        // correct or retract this entry between the read and the update.
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| MemoryError::Io(e.to_string()))?;
        let mut entry = tx
            .query_row(
                "SELECT data FROM memory_entries WHERE id = ?1",
                params![id],
                Self::parse,
            )
            .optional()
            .map_err(|e| MemoryError::Io(e.to_string()))?
            .ok_or_else(|| MemoryError::NotFound(id.to_string()))?;
        entry.access_count = entry.access_count.saturating_add(1);
        entry.last_accessed = Some(Utc::now());
        let data = serde_json::to_string(&entry).map_err(|e| MemoryError::Io(e.to_string()))?;
        tx.execute(
            "UPDATE memory_entries SET data = ?2 WHERE id = ?1",
            params![id, data],
        )
        .map_err(|e| MemoryError::Io(e.to_string()))?;
        tx.commit().map_err(|e| MemoryError::Io(e.to_string()))
    }

    fn touch_many(&self, ids: &[String]) -> Result<(), MemoryError> {
        if ids.is_empty() {
            return Ok(());
        }
        // One writer transaction for every access record: the per-row
        // read-modify-write stays atomic, the commit happens once.
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| MemoryError::Io(e.to_string()))?;
        for id in ids {
            if let Some(mut entry) = tx
                .query_row(
                    "SELECT data FROM memory_entries WHERE id = ?1",
                    params![id],
                    Self::parse,
                )
                .optional()
                .map_err(|e| MemoryError::Io(e.to_string()))?
            {
                entry.access_count = entry.access_count.saturating_add(1);
                entry.last_accessed = Some(Utc::now());
                let data =
                    serde_json::to_string(&entry).map_err(|e| MemoryError::Io(e.to_string()))?;
                tx.execute(
                    "UPDATE memory_entries SET data = ?2 WHERE id = ?1",
                    params![id, data],
                )
                .map_err(|e| MemoryError::Io(e.to_string()))?;
            }
        }
        tx.commit().map_err(|e| MemoryError::Io(e.to_string()))
    }

    fn delete(&self, id: &str) -> Result<(), MemoryError> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM memory_links WHERE from_id = ?1 OR to_id = ?1",
            params![id],
        )
        .map_err(|e| MemoryError::Io(e.to_string()))?;
        conn.execute("DELETE FROM memory_entries WHERE id = ?1", params![id])
            .map_err(|e| MemoryError::Io(e.to_string()))?;
        Ok(())
    }

    fn parse_link(row: &rusqlite::Row<'_>) -> Result<MemoryLink, rusqlite::Error> {
        let kind: String = row.get(2)?;
        let kind = serde_json::from_value(serde_json::Value::String(kind))
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let created: String = row.get(5)?;
        Ok(MemoryLink {
            from: row.get(0)?,
            to: row.get(1)?,
            kind,
            weight: row.get(3)?,
            note: row.get(4)?,
            created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
        })
    }

    fn link(&self, link: &MemoryLink) -> Result<MemoryLink, MemoryError> {
        if link.from == link.to {
            return Err(MemoryError::Invalid(
                "cannot link an entry to itself".into(),
            ));
        }
        if !(0.0..=1.0).contains(&link.weight) || !link.weight.is_finite() {
            return Err(MemoryError::Invalid(
                "link weight must be between 0 and 1".into(),
            ));
        }
        if link.note.chars().count() > 500 {
            return Err(MemoryError::Invalid("link note is too long".into()));
        }
        if self.get(&link.from)?.is_none() || self.get(&link.to)?.is_none() {
            return Err(MemoryError::Invalid(
                "both link endpoints must exist".to_string(),
            ));
        }
        let mut stored = link.clone();
        if stored.created_at.timestamp() == 0 {
            stored.created_at = Utc::now();
        }
        let kind = serde_json::to_value(stored.kind)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_else(|| "relates_to".to_string());
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO memory_links (from_id, to_id, kind, weight, note, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(from_id, to_id, kind) DO UPDATE SET
               weight=excluded.weight, note=excluded.note",
            params![
                stored.from,
                stored.to,
                kind,
                stored.weight,
                stored.note,
                stored.created_at.to_rfc3339()
            ],
        )
        .map_err(|e| MemoryError::Io(e.to_string()))?;
        Ok(stored)
    }

    fn unlink(&self, from: &str, to: &str, kind: LinkKind) -> Result<(), MemoryError> {
        let kind = serde_json::to_value(kind)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_else(|| "relates_to".to_string());
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM memory_links WHERE from_id = ?1 AND to_id = ?2 AND kind = ?3",
            params![from, to, kind],
        )
        .map_err(|e| MemoryError::Io(e.to_string()))?;
        Ok(())
    }

    fn links(&self, id: &str, direction: LinkDirection) -> Result<Vec<MemoryLink>, MemoryError> {
        let (sql, param) = match direction {
            LinkDirection::Outgoing => (
                "SELECT from_id, to_id, kind, weight, note, created_at FROM memory_links WHERE from_id = ?1 ORDER BY weight DESC, to_id",
                id,
            ),
            LinkDirection::Incoming => (
                "SELECT from_id, to_id, kind, weight, note, created_at FROM memory_links WHERE to_id = ?1 ORDER BY weight DESC, from_id",
                id,
            ),
            LinkDirection::Both => (
                "SELECT from_id, to_id, kind, weight, note, created_at FROM memory_links WHERE from_id = ?1 OR to_id = ?1 ORDER BY weight DESC, from_id, to_id",
                id,
            ),
        };
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| MemoryError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![param], Self::parse_link)
            .map_err(|e| MemoryError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| MemoryError::Io(e.to_string()))
    }

    fn read_links(&self) -> Result<Vec<MemoryLink>, MemoryError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT from_id, to_id, kind, weight, note, created_at FROM memory_links ORDER BY weight DESC")
            .map_err(|e| MemoryError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], Self::parse_link)
            .map_err(|e| MemoryError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| MemoryError::Io(e.to_string()))
    }

    fn record_dream(&self, run: &DreamRun) -> Result<(), MemoryError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO dream_runs (id, scope, phase, sources, created, proposals, preimages, applied, summary, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                run.id,
                serde_json::to_string(&run.scope).map_err(|e| MemoryError::Io(e.to_string()))?,
                run.phase,
                serde_json::to_string(&run.sources).map_err(|e| MemoryError::Io(e.to_string()))?,
                serde_json::to_string(&run.created).map_err(|e| MemoryError::Io(e.to_string()))?,
                serde_json::to_string(&run.proposals).map_err(|e| MemoryError::Io(e.to_string()))?,
                serde_json::to_string(&run.preimages).map_err(|e| MemoryError::Io(e.to_string()))?,
                run.applied as i64,
                run.summary,
                run.created_at.to_rfc3339()
            ],
        )
        .map_err(|e| MemoryError::Io(e.to_string()))?;
        Ok(())
    }

    fn dreams(&self, limit: usize) -> Result<Vec<DreamRun>, MemoryError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT id, scope, phase, sources, created, proposals, preimages, applied, summary, created_at FROM dream_runs ORDER BY created_at DESC")
            .map_err(|e| MemoryError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                let scope: String = row.get(1)?;
                let sources: String = row.get(3)?;
                let created: String = row.get(4)?;
                let proposals: String = row.get(5)?;
                let preimages: String = row.get(6)?;
                let applied: i64 = row.get(7)?;
                let at: String = row.get(9)?;
                Ok(DreamRun {
                    id: row.get(0)?,
                    scope: serde_json::from_str(&scope)
                        .map_err(|_| rusqlite::Error::InvalidQuery)?,
                    phase: row.get(2)?,
                    sources: serde_json::from_str(&sources)
                        .map_err(|_| rusqlite::Error::InvalidQuery)?,
                    created: serde_json::from_str(&created)
                        .map_err(|_| rusqlite::Error::InvalidQuery)?,
                    proposals: serde_json::from_str(&proposals)
                        .map_err(|_| rusqlite::Error::InvalidQuery)?,
                    preimages: serde_json::from_str(&preimages)
                        .map_err(|_| rusqlite::Error::InvalidQuery)?,
                    applied: applied != 0,
                    summary: row.get(8)?,
                    created_at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                })
            })
            .map_err(|e| MemoryError::Io(e.to_string()))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| MemoryError::Io(e.to_string()))?);
            if limit > 0 && out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    fn count_links(&self) -> Result<usize, MemoryError> {
        self.lock()?
            .query_row("SELECT COUNT(*) FROM memory_links", [], |row| {
                row.get::<_, i64>(0).map(|count| count as usize)
            })
            .map_err(|e| MemoryError::Io(e.to_string()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkDirection {
    Incoming,
    Outgoing,
    Both,
}
