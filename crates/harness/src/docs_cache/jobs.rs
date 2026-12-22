//! Background jobs for the documentation cache.
//!
//! A job is the unit of background work and follows the controller
//! durability rules: the job row is persisted before any effect, each page
//! fetch has a stable effect key, heartbeats prove the worker is alive, and
//! a restart resumes queued work without replaying unknown effects.

use crate::docs_cache::store::{DocsStore, VersionOrigin, VersionState};
use crate::effect::EffectLedger;
use crate::resource_guard::Scope;
use crate::secret_store::SecretStore;
use crate::usage::UsageLedger;
use chrono::{DateTime, Duration, Utc};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;
use uuid::Uuid;

/// A job kind. DC2 runs `fetch`, `refresh` and `index`; `embed` arrives with
/// DC3 and `remove` with the removal flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobKind {
    Fetch,
    Refresh,
    Index,
    Embed,
    Remove,
}

impl JobKind {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Fetch => "fetch",
            Self::Refresh => "refresh",
            Self::Index => "index",
            Self::Embed => "embed",
            Self::Remove => "remove",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "fetch" => Self::Fetch,
            "refresh" => Self::Refresh,
            "index" => Self::Index,
            "embed" => Self::Embed,
            "remove" => Self::Remove,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    Canceled,
}

impl JobState {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "canceled" => Self::Canceled,
            _ => return None,
        })
    }
}

/// One background job row. Progress and errors are honest: a missing number
/// stays missing, and a failure names its reason.
#[derive(Clone, Debug, Serialize)]
pub struct Job {
    pub id: String,
    pub kind: JobKind,
    pub library_id: i64,
    pub version_id: Option<i64>,
    pub state: JobState,
    pub pages_done: u64,
    /// None until the crawl knows the total. Never a guess.
    pub pages_total: Option<u64>,
    pub bytes_fetched: u64,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub heartbeat_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub cancel_requested: bool,
    pub requeues: u32,
}

/// A job whose heartbeat is older than this belongs to a dead worker.
pub(crate) const HEARTBEAT_TIMEOUT: Duration = Duration::seconds(120);
const WORKER_LOST: &str = "worker lost";

/// The built-in resource a docs job holds while it does network work. The
/// capacity is 2 by default and can be changed like other resources.
pub(crate) const DOCS_RESOURCE: &str = "docs";
const DOCS_TICKET_HOLD_SECONDS: u64 = 7200;

/// How the docs worker reaches the network. `politeness_ms: Some(n)`
/// overrides the per-source politeness for every request; tests use it to
/// keep the suite fast.
#[derive(Clone, Debug)]
pub struct FetchConfig {
    /// Extra host:port entries that pass the non-public address check.
    pub allowlist: Vec<String>,
    /// The controller's own listen address, blocked as a fetch target.
    pub controller_address: Option<SocketAddr>,
    /// Optional politeness override in milliseconds per host.
    pub politeness_ms: Option<u64>,
}

impl FetchConfig {
    pub(crate) fn destinations(&self) -> crate::browser_proxy::Destinations {
        crate::browser_proxy::Destinations {
            allowlist: self.allowlist.clone(),
            controller: self.controller_address,
        }
    }
}

/// The stable effect key for one page fetch inside one job. A restart never
/// replays a fetch whose outcome is already recorded.
pub fn page_effect_key(job_id: &str, uri: &str) -> String {
    crate::effect::effect_key(&["docs-page-v1", job_id, uri])
}

fn error(err: impl std::fmt::Display) -> String {
    format!("docs job: {err}")
}

fn timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339()
}

impl DocsStore {
    /// Persist the job intent before any effect. Returns the new job row.
    pub fn create_job(
        &self,
        kind: JobKind,
        library_id: i64,
        version_id: Option<i64>,
    ) -> Result<Job, String> {
        let id = format!("docs-job-{}", Uuid::new_v4());
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO jobs (id, kind, library_id, version_id, state, created_at)
             VALUES (?1, ?2, ?3, ?4, 'queued', ?5)",
            params![
                id,
                kind.key(),
                library_id,
                version_id,
                timestamp(Utc::now())
            ],
        )
        .map_err(error)?;
        drop(conn);
        self.job(&id)
            .map_err(|err| error(err))?
            .ok_or_else(|| error("job vanished after insert"))
    }

    pub fn job(&self, id: &str) -> Result<Option<Job>, String> {
        let conn = self.lock()?;
        optional_ok(conn.query_row(
            "SELECT id, kind, library_id, version_id, state, pages_done, pages_total,
                bytes_fetched, error, created_at, started_at, heartbeat_at, finished_at,
                cancel_requested, requeues
             FROM jobs WHERE id = ?1",
            params![id],
            job_row,
        ))
    }

    /// Jobs for one library, or all jobs when no library is named.
    pub fn jobs(&self, library: Option<&str>) -> Result<Vec<Job>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT j.id, j.kind, j.library_id, j.version_id, j.state, j.pages_done,
                    j.pages_total, j.bytes_fetched, j.error, j.created_at, j.started_at,
                    j.heartbeat_at, j.finished_at, j.cancel_requested, j.requeues
                 FROM jobs j
                 JOIN libraries l ON l.id = j.library_id
                 WHERE (?1 IS NULL OR l.name = ?1)
                 ORDER BY j.created_at, j.id",
            )
            .map_err(error)?;
        let rows = stmt
            .query_map(params![library], job_row)
            .map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?;
        Ok(rows)
    }

    /// Claim the oldest queued job, or None when nothing is queued.
    pub(crate) fn claim_next_job(&self) -> Result<Option<Job>, String> {
        let conn = self.lock()?;
        let id: Option<String> = optional_ok(conn.query_row(
            "SELECT id FROM jobs WHERE state = 'queued'
             ORDER BY created_at, id LIMIT 1",
            [],
            |row| row.get(0),
        ))?;
        let Some(id) = id else { return Ok(None) };
        let now = Utc::now();
        conn.execute(
            "UPDATE jobs SET state = 'running', started_at = ?2, heartbeat_at = ?2,
                error = NULL
             WHERE id = ?1 AND state = 'queued'",
            params![id, timestamp(now)],
        )
        .map_err(error)?;
        drop(conn);
        self.job(&id)
    }

    /// Put a claimed job back into the queue, stating why it cannot run.
    pub(crate) fn requeue_job(&self, id: &str, note: &str) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE jobs SET state = 'queued', started_at = NULL, heartbeat_at = NULL,
                error = ?2
             WHERE id = ?1 AND state = 'running'",
            params![id, note],
        )
        .map_err(error)?;
        Ok(())
    }

    /// Record progress and prove the worker is alive.
    pub(crate) fn job_progress(
        &self,
        id: &str,
        pages_done: u64,
        bytes_fetched: u64,
        pages_total: Option<u64>,
    ) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE jobs SET pages_done = ?2, bytes_fetched = ?3,
                pages_total = COALESCE(?4, pages_total), heartbeat_at = ?5
             WHERE id = ?1",
            params![
                id,
                pages_done as i64,
                bytes_fetched as i64,
                pages_total.map(|n| n as i64),
                timestamp(Utc::now())
            ],
        )
        .map_err(error)?;
        Ok(())
    }

    /// A heartbeat without a new page, for long steps between pages.
    pub(crate) fn job_heartbeat(&self, id: &str) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE jobs SET heartbeat_at = ?2 WHERE id = ?1",
            params![id, timestamp(Utc::now())],
        )
        .map_err(error)?;
        Ok(())
    }

    pub fn request_job_cancel(&self, id: &str) -> Result<(), String> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "UPDATE jobs SET cancel_requested = 1
                 WHERE id = ?1 AND state IN ('queued','running')",
                params![id],
            )
            .map_err(error)?;
        if changed == 0 {
            return Err(format!(
                "docs job {id} is not queued or running; cancellation cannot apply"
            ));
        }
        Ok(())
    }

    pub(crate) fn set_job_state(
        &self,
        id: &str,
        state: JobState,
        result_error: Option<&str>,
    ) -> Result<(), String> {
        let conn = self.lock()?;
        let now = timestamp(Utc::now());
        conn.execute(
            "UPDATE jobs SET state = ?2, error = ?3, finished_at = ?4
             WHERE id = ?1",
            params![id, state.key(), result_error, now],
        )
        .map_err(error)?;
        Ok(())
    }

    /// Recover jobs whose worker died: a running job with a stale heartbeat
    /// is marked failed with "worker lost" and re-queued once. Returns how
    /// many jobs were recovered.
    pub fn recover_stale_jobs(&self) -> Result<u32, String> {
        let cutoff = timestamp(Utc::now() - HEARTBEAT_TIMEOUT);
        let conn = self.lock()?;
        let stale: Vec<String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT id FROM jobs
                     WHERE state = 'running'
                       AND (heartbeat_at IS NULL OR heartbeat_at < ?1)",
                )
                .map_err(error)?;
            let rows = stmt
                .query_map(params![cutoff], |row| row.get(0))
                .map_err(error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(error)?;
            rows
        };
        let mut recovered = 0;
        for id in stale {
            // One broken row must not block the recovery of the others.
            match recover_job(&conn, &id) {
                Ok(()) => recovered += 1,
                Err(err) => eprintln!("docs job {id} was not recovered: {err}"),
            }
        }
        Ok(recovered)
    }

    /// Test support: force a job into the running state with a heartbeat
    /// that is already old, as a crash would leave it.
    #[doc(hidden)]
    pub fn force_job_running_with_stale_heartbeat(
        &self,
        id: &str,
        age: Duration,
    ) -> Result<(), String> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "UPDATE jobs SET state = 'running', started_at = ?2, heartbeat_at = ?2
                 WHERE id = ?1 AND state = 'queued'",
                params![id, timestamp(Utc::now() - age)],
            )
            .map_err(error)?;
        if changed == 0 {
            return Err(error(format!("job {id} is not queued")));
        }
        Ok(())
    }
}

/// Re-queue a job with a lost worker once, then fail it.
fn recover_job(conn: &rusqlite::Connection, id: &str) -> rusqlite::Result<()> {
    let requeued = conn.execute(
        "UPDATE jobs SET state = 'queued', requeues = requeues + 1,
            started_at = NULL, heartbeat_at = NULL, error = ?2
         WHERE id = ?1 AND requeues = 0",
        params![id, WORKER_LOST],
    )?;
    if requeued == 0 {
        conn.execute(
            "UPDATE jobs SET state = 'failed', error = ?2, finished_at = ?3
             WHERE id = ?1",
            params![id, WORKER_LOST, timestamp(Utc::now())],
        )?;
    }
    Ok(())
}

fn optional_ok<T>(result: rusqlite::Result<T>) -> Result<Option<T>, String> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(err) => Err(error(err)),
    }
}

fn job_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Job> {
    let parse = |value: Option<String>| -> rusqlite::Result<Option<DateTime<Utc>>> {
        match value {
            None => Ok(None),
            Some(value) => value.parse::<DateTime<Utc>>().map(Some).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(err),
                )
            }),
        }
    };
    Ok(Job {
        id: row.get(0)?,
        kind: JobKind::from_key(&row.get::<_, String>(1)?).unwrap_or(JobKind::Remove),
        library_id: row.get(2)?,
        version_id: row.get(3)?,
        state: JobState::from_key(&row.get::<_, String>(4)?).unwrap_or(JobState::Failed),
        pages_done: row.get::<_, i64>(5)?.max(0) as u64,
        pages_total: row.get::<_, Option<i64>>(6)?.map(|n| n.max(0) as u64),
        bytes_fetched: row.get::<_, i64>(7)?.max(0) as u64,
        error: row.get(8)?,
        created_at: parse(Some(row.get::<_, String>(9)?))?.unwrap_or_else(Utc::now),
        started_at: parse(row.get::<_, Option<String>>(10)?)?,
        heartbeat_at: parse(row.get::<_, Option<String>>(11)?)?,
        finished_at: parse(row.get::<_, Option<String>>(12)?)?,
        cancel_requested: row.get::<_, bool>(13)?,
        requeues: row.get::<_, i64>(14)?.max(0) as u32,
    })
}

/// The docs job runner. One runner processes one job at a time.
pub struct JobContext<'a> {
    pub store: &'a DocsStore,
    pub effects: &'a EffectLedger,
    pub resources: Arc<crate::resource_guard::Store>,
    pub config: FetchConfig,
    /// The usage ledger, when the runner is attached to a controller.
    /// Embedding batches record their charge through it.
    pub usage: Option<&'a UsageLedger>,
    /// The secret store, when the runner is attached to a controller.
    /// Embedding keys are named secrets in it.
    pub secrets: Option<&'a SecretStore>,
}

/// The outcome of running one job, for honest reporting.
#[derive(Clone, Debug)]
pub struct JobOutcome {
    pub job: Job,
    pub pages_fetched: u64,
    pub pages_skipped_completed: u64,
    pub bytes_fetched: u64,
}

impl<'a> JobContext<'a> {
    /// Recover jobs left by a dead worker. Call before running anything.
    pub fn recover_stale(&self) -> Result<u32, String> {
        self.store.recover_stale_jobs()
    }

    /// Run every queued job in order. Returns how many jobs ran. A job that
    /// cannot get a docs slot goes back to the queue and stops the sweep;
    /// the next sweep retries it.
    pub fn run_pending(&self) -> Result<u32, String> {
        self.run_pending_with_hook(&mut || {})
    }

    /// Run every queued job with a hook after each finished page. The hook
    /// lets tests observe progress between pages; production passes nothing.
    pub fn run_pending_with_hook(&self, after_page: &mut dyn FnMut()) -> Result<u32, String> {
        let mut ran = 0;
        let mut failure = None;
        loop {
            let Some(job) = self.store.claim_next_job()? else {
                break;
            };
            match self.run_claimed(&job, Some(after_page)) {
                Ok(true) => ran += 1,
                Ok(false) => break,
                // This job stays running until the stale sweep closes it.
                Err(err) => {
                    failure.get_or_insert(err);
                }
            }
        }
        failure.map_or(Ok(ran), Err)
    }

    /// Run one claimed job. Returns false when the job went back to the
    /// queue without running, so the sweep must stop.
    fn run_claimed(
        &self,
        job: &Job,
        mut after_page: Option<&mut dyn FnMut()>,
    ) -> Result<bool, String> {
        if job.cancel_requested {
            self.store
                .set_job_state(&job.id, JobState::Canceled, None)?;
            return Ok(true);
        }
        let Some(ticket) = self.acquire_docs_ticket(job) else {
            self.store.requeue_job(
                &job.id,
                "waiting for a docs resource slot; the job stays queued",
            )?;
            return Ok(false);
        };
        let mut noop = || {};
        let hook: &mut dyn FnMut() = match after_page.as_deref_mut() {
            Some(hook) => hook,
            None => &mut noop,
        };
        let outcome = match job.kind {
            JobKind::Fetch | JobKind::Refresh => self.run_website_job(job, ticket, hook),
            JobKind::Index => self.run_index_job(job, ticket),
            JobKind::Embed => self.run_embed_job(job, ticket),
            JobKind::Remove => Err("library removal is not wired yet".to_string()),
        };
        match outcome {
            Ok(outcome) => {
                let _ = outcome;
                Ok(true)
            }
            Err(err) => {
                self.store
                    .set_job_state(&job.id, JobState::Failed, Some(&err))?;
                Ok(true)
            }
        }
    }

    /// Take one docs slot for the job, or None when the slots are taken.
    /// The ticket releases when the guard drops.
    fn acquire_docs_ticket(&self, job: &Job) -> Option<DocsTicket> {
        let run_id = format!("docs-{}", job.id);
        let scope = Scope::new(self.resources.clone(), &run_id, Some("docs-worker"), None);
        let ticket = scope
            .acquire(DOCS_RESOURCE, false, Some(DOCS_TICKET_HOLD_SECONDS))
            .ok()?;
        if ticket.state != "held" {
            let _ = scope.release(&ticket.id);
            return None;
        }
        Some(DocsTicket {
            scope,
            id: ticket.id,
        })
    }

    /// Whether a job carries a cancellation request. Checked between units
    /// of work, never inside one.
    fn cancellation_requested(&self, job_id: &str) -> Result<bool, String> {
        Ok(self
            .store
            .job(job_id)
            .map_err(|err| error(err))?
            .map(|job| job.cancel_requested)
            .unwrap_or(false))
    }

    fn run_website_job(
        &self,
        job: &Job,
        _ticket: DocsTicket,
        after_page: &mut dyn FnMut(),
    ) -> Result<JobOutcome, String> {
        let library = self
            .store
            .library(job.library_id)
            .ok_or_else(|| error("the library no longer exists"))?;
        if library.kind != crate::docs_cache::store::SourceKind::Website {
            return Err(error(format!(
                "library {} is not a website source",
                library.name
            )));
        }
        let version_id = if job.kind == JobKind::Refresh {
            // A refresh names the version it wants; only an unnamed refresh
            // falls back to the library's first version. The requested one
            // must never be silently replaced by another.
            match job.version_id {
                Some(requested) => {
                    let versions = self.store.versions(library.id)?;
                    if !versions.iter().any(|version| version.id == requested) {
                        return Err(error(format!(
                            "version {requested} does not belong to library {}",
                            library.name
                        )));
                    }
                    requested
                }
                None => {
                    let versions = self.store.versions(library.id)?;
                    versions
                        .first()
                        .ok_or_else(|| error("nothing has been fetched for this library yet"))?
                        .id
                }
            }
        } else {
            self.store.ensure_version(
                library.id,
                "current",
                VersionState::Fetching,
                VersionOrigin::Manual,
            )?
        };
        let limits = self.store.source_limits(library.id)?.unwrap_or_default();
        let root = url::Url::parse(&library.source_ref)
            .map_err(|_| error(format!("invalid source URL {}", library.source_ref)))?;
        let crawl = crate::docs_cache::fetch::crawl_website(
            self, job, version_id, &root, &limits, after_page,
        )?;
        if !crawl.canceled && crawl.nothing_read() {
            return Err(error(crawl.failure_note()));
        }
        if crawl.canceled {
            self.store
                .set_job_state(&job.id, JobState::Canceled, None)?;
        } else {
            // Embed what was fetched, when a provider is configured. A
            // failure fails the job with the provider's reason; the pages
            // stay stored and the next run re-checks them.
            crate::docs_cache::embed::embed_library(self, &job.id, library.id, Some(version_id))?;
            if self.cancellation_requested(&job.id)? {
                self.store
                    .set_job_state(&job.id, JobState::Canceled, None)?;
            } else {
                // Done, but honest about a limit or about skipped pages.
                if crawl.stopped.is_none() {
                    self.store
                        .set_version_state(version_id, VersionState::Indexed, Utc::now())?;
                }
                let note: Vec<String> = crawl
                    .stopped
                    .clone()
                    .into_iter()
                    .chain(crawl.skip_note())
                    .collect();
                let note = (!note.is_empty()).then(|| note.join("; "));
                self.store
                    .set_job_state(&job.id, JobState::Done, note.as_deref())?;
            }
        }
        Ok(JobOutcome {
            job: self
                .store
                .job(&job.id)
                .map_err(|err| error(err))?
                .ok_or_else(|| error("job vanished"))?,
            pages_fetched: crawl.pages_fetched,
            pages_skipped_completed: crawl.pages_skipped_completed,
            bytes_fetched: crawl.bytes_fetched,
        })
    }

    fn run_index_job(&self, job: &Job, _ticket: DocsTicket) -> Result<JobOutcome, String> {
        let library = self
            .store
            .library(job.library_id)
            .ok_or_else(|| error("the library no longer exists"))?;
        let _ = self.store.job_heartbeat(&job.id);
        let explorer = crate::fs::FileExplorer::new(crate::fs::FileExplorer::default_roots());
        let report = self.store.index_local(library.id, &explorer)?;
        // Embed the indexed chunks, when a provider is configured.
        crate::docs_cache::embed::embed_library(self, &job.id, library.id, None)?;
        if self.cancellation_requested(&job.id)? {
            self.store
                .set_job_state(&job.id, JobState::Canceled, None)?;
        } else {
            self.store.set_job_state(&job.id, JobState::Done, None)?;
        }
        Ok(JobOutcome {
            job: self
                .store
                .job(&job.id)
                .map_err(|err| error(err))?
                .ok_or_else(|| error("job vanished"))?,
            pages_fetched: report.pages as u64,
            pages_skipped_completed: 0,
            bytes_fetched: report.bytes as u64,
        })
    }

    fn run_embed_job(&self, job: &Job, _ticket: DocsTicket) -> Result<JobOutcome, String> {
        let library = self
            .store
            .library(job.library_id)
            .ok_or_else(|| error("the library no longer exists"))?;
        let _ = self.store.job_heartbeat(&job.id);
        let report =
            crate::docs_cache::embed::embed_library(self, &job.id, library.id, job.version_id)?;
        if self.cancellation_requested(&job.id)? {
            self.store
                .set_job_state(&job.id, JobState::Canceled, None)?;
        } else {
            self.store.set_job_state(&job.id, JobState::Done, None)?;
        }
        Ok(JobOutcome {
            job: self
                .store
                .job(&job.id)
                .map_err(|err| error(err))?
                .ok_or_else(|| error("job vanished"))?,
            pages_fetched: report.chunks,
            pages_skipped_completed: 0,
            bytes_fetched: 0,
        })
    }
}

/// A held docs ticket. Dropping it releases the slot.
pub(crate) struct DocsTicket {
    scope: Scope,
    id: String,
}

impl Drop for DocsTicket {
    fn drop(&mut self) {
        let _ = self.scope.release(&self.id);
    }
}

/// Slots held outside the job runner, for tests and operator holds.
pub struct HeldDocsSlots {
    holds: Vec<(Scope, String)>,
}

impl Drop for HeldDocsSlots {
    fn drop(&mut self) {
        for (scope, id) in self.holds.drain(..) {
            let _ = scope.release(&id);
        }
    }
}

/// Hold `count` docs slots until the guard drops. Each hold is its own
/// scope: the resource guard refuses a second ticket from one run while a
/// first one is held, so one scope cannot hold two slots.
pub fn hold_docs_slots(controller: &crate::controller::Controller, count: usize) -> HeldDocsSlots {
    let mut holds = Vec::new();
    for _ in 0..count {
        let run_id = format!("docs-hold-{}", Uuid::new_v4());
        let scope = Scope::new(
            controller.resources.clone(),
            &run_id,
            Some("docs-hold"),
            None,
        );
        match scope.acquire(DOCS_RESOURCE, false, Some(DOCS_TICKET_HOLD_SECONDS)) {
            Ok(ticket) if ticket.state == "held" => holds.push((scope, ticket.id)),
            Ok(ticket) => {
                let _ = scope.release(&ticket.id);
                break;
            }
            Err(_) => break,
        }
    }
    HeldDocsSlots { holds }
}
