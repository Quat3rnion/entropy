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

    fn write_event(&self, event: &TraceEvent, detail: &str, sensitive: bool) -> Result<(), String> {
        self.0
            .transaction(|tx| Self::insert(tx, event, detail, sensitive))
    }
}
