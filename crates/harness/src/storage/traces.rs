use super::*;
use crate::storage::surreal::{Db, Query};

#[derive(Debug)]
pub(super) struct SurrealStorage(Db);

#[derive(Deserialize)]
struct EventRow {
    data: TraceEvent,
    sensitive: bool,
}

impl SurrealStorage {
    pub(super) fn new(db: Db) -> Self {
        Self(db)
    }

    fn insert(
        tx: &Query<'_>,
        event: &TraceEvent,
        detail: &str,
        sensitive: bool,
    ) -> Result<(), String> {
        let session: Option<TraceSession> = tx.get("entropy_trace", &event.session_id)?;
        SqliteTraceStore::require_open_session(usize::from(
            session.is_some_and(|session| session.finished_at.is_none()),
        ))?;
        let seq = tx.next("trace_event")?;
        tx.exec("CREATE ONLY type::record('entropy_trace_event', $seq) SET seq=$seq, data=$data, sensitive=$sensitive RETURN NONE",
            json!({"seq":seq, "data":sanitize(event, detail), "sensitive":sensitive}))
    }

    fn events(tx: &Query<'_>, session: &mut TraceSession) -> Result<(), String> {
        let events: Vec<EventRow> = tx.value(
            "SELECT data, sensitive, seq FROM entropy_trace_event WHERE data.session_id=$id ORDER BY seq",
            json!({"id":session.id}),
        )?;
        materialize_events(
            session,
            events.into_iter().map(|row| (row.data, row.sensitive)),
        );
        Ok(())
    }
}

impl TraceStorage for SurrealStorage {
    fn start(&self, agent: &str, goal: &str) -> Result<TraceSession, String> {
        let session = TraceSession {
            id: format!("trace-{}", Uuid::new_v4()),
            agent: TraceStore::redact(agent),
            goal: TraceStore::redact(goal),
            status: TraceOutcome::Unknown,
            started_at: Utc::now(),
            finished_at: None,
            events: Vec::new(),
            metadata: metadata(None, None, None),
        };
        self.0.transaction(|tx| {
            let seq = tx.next("trace")?;
            tx.exec("CREATE ONLY type::record('entropy_trace', $id) SET seq=$seq, data=$data RETURN NONE",
                json!({"id":session.id,"seq":seq,"data":session}))
        })?;
        Ok(session)
    }

    fn finish_with_events(
        &self,
        session_id: &str,
        outcome: TraceOutcome,
        events: &[TraceEvent],
    ) -> Result<(), String> {
        self.0.transaction(|tx| {
            for event in events {
                Self::insert(tx, event, &event.detail, false)?;
            }
            let changed: Option<TraceSession> = tx.value(
                "UPDATE ONLY type::record('entropy_trace', $id)
                 SET data.status=$outcome, data.finished_at=$at
                 WHERE data.finished_at=NULL RETURN VALUE data",
                json!({"id":session_id,"outcome":outcome,"at":Utc::now()}),
            )?;
            SqliteTraceStore::require_open_session(usize::from(changed.is_some()))
        })
    }

    fn get(&self, session_id: &str) -> Result<Option<TraceSession>, String> {
        self.0.transaction(|tx| {
            let mut session = tx.get("entropy_trace", session_id)?;
            if let Some(session) = &mut session {
                Self::events(tx, session)?;
            }
            Ok(session)
        })
    }

    fn list(&self) -> Result<Vec<TraceSession>, String> {
        self.0.transaction(|tx| {
            let mut sessions: Vec<_> = tx.value(
                "SELECT VALUE data FROM entropy_trace ORDER BY seq",
                json!({}),
            )?;
            for session in &mut sessions {
                Self::events(tx, session)?;
            }
            Ok(sessions)
        })
    }

    fn list_summaries(&self, limit: usize, offset: usize) -> Result<TraceSummaryPage, String> {
        let limit = limit.clamp(1, SUMMARY_LIMIT_MAX);
        self.0.transaction(|tx| {
            let totals: Vec<i64> = tx.value(
                "SELECT VALUE count() FROM entropy_trace GROUP ALL",
                json!({}),
            )?;
            let total = totals.first().copied().unwrap_or(0).max(0) as usize;
            // Header fields only; the event payload records stay unread.
            let mut summaries: Vec<TraceSummary> = tx.value(
                "SELECT VALUE {id: data.id, agent: data.agent, goal: data.goal, status: data.status, started_at: data.started_at, finished_at: data.finished_at}
                 FROM entropy_trace ORDER BY seq LIMIT $limit START $offset",
                json!({"limit": i64::try_from(limit).unwrap_or(0), "offset": i64::try_from(offset).unwrap_or(0)}),
            )?;
            if !summaries.is_empty() {
                // Grouping stays in Rust so the count query cannot drift with
                // GROUP BY support across server versions (same precedent as
                // the session project activity read).
                let ids: Vec<String> = summaries.iter().map(|summary| summary.id.clone()).collect();
                let sids: Vec<Value> = tx.value(
                    "SELECT VALUE data.session_id FROM entropy_trace_event WHERE data.session_id IN $ids",
                    json!({"ids": ids}),
                )?;
                let mut counts: std::collections::HashMap<String, usize> = Default::default();
                for sid in sids {
                    if let Some(sid) = sid.as_str() {
                        *counts.entry(sid.to_string()).or_default() += 1;
                    }
                }
                for summary in &mut summaries {
                    summary.event_count = counts.get(&summary.id).copied().unwrap_or(0);
                }
            }
            Ok(TraceSummaryPage {
                sessions: summaries,
                total,
                limit,
                offset,
            })
        })
    }

    fn find_summary(&self, session_id: &str) -> Result<Option<TraceSummary>, String> {
        self.0.transaction(|tx| {
            // The record id is the primary key; the count read stays on the
            // by_trace index and never loads event payloads.
            let stored: Option<TraceSession> = tx.get("entropy_trace", session_id)?;
            let Some(session) = stored else { return Ok(None) };
            let mut summary = TraceSummary {
                id: session.id,
                agent: session.agent,
                goal: session.goal,
                status: session.status,
                started_at: session.started_at,
                finished_at: session.finished_at,
                event_count: 0,
            };
            let totals: Vec<i64> = tx.value(
                "SELECT VALUE count() FROM entropy_trace_event WHERE data.session_id = $id GROUP ALL",
                json!({"id": session_id}),
            )?;
            summary.event_count = totals.first().copied().unwrap_or(0).max(0) as usize;
            Ok(Some(summary))
        })
    }

    fn write_event(&self, event: &TraceEvent, detail: &str, sensitive: bool) -> Result<(), String> {
        self.0
            .transaction(|tx| Self::insert(tx, event, detail, sensitive))
    }
}
