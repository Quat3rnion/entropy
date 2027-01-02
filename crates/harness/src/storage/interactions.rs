use super::*;
use crate::storage::surreal::{time, Db};
use std::sync::Mutex;

#[derive(Debug)]
pub(super) struct SurrealStorage {
    db: Db,
    changed: Condvar,
    epoch: Mutex<()>,
}

impl SurrealStorage {
    pub(super) fn new(db: Db) -> Self {
        Self {
            db,
            changed: Condvar::new(),
            epoch: Mutex::new(()),
        }
    }
}

impl InteractionStorage for SurrealStorage {
    fn create(
        &self,
        kind: Kind,
        project: &str,
        card: Option<&str>,
        session: Option<&str>,
        agent: &str,
        payload: Value,
    ) -> Result<Interaction, String> {
        let display_only = kind == Kind::Render && payload["await"] == "none";
        let deferred = kind == Kind::Render && payload["await"] == "later";
        let at = Utc::now();
        let item = Interaction {
            id: format!("intr-{}", Uuid::new_v4()),
            kind,
            project_id: project.into(),
            card_id: card.map(str::to_owned),
            session_id: session.map(str::to_owned),
            agent: agent.into(),
            payload,
            state: if display_only {
                State::Answered
            } else {
                State::Pending
            },
            answer: None,
            summary: None,
            created_at: at,
            answered_at: display_only.then_some(at),
        };
        self.db.read().exec(
            "CREATE ONLY type::record('entropy_interaction', $id) SET data=$item, deferred=$deferred, at=$at, resolved_at=$resolved RETURN NONE",
            json!({"id":item.id,"item":item,"deferred":deferred,"at":time(at),"resolved":item.answered_at.map(time)}),
        )?;
        Ok(item)
    }

    fn get(&self, id: &str) -> Result<Option<Interaction>, String> {
        self.db.read().get("entropy_interaction", id)
    }

    fn list(&self, filter: Filter<'_>) -> Result<Vec<Interaction>, String> {
        self.db.read().value(
            "SELECT VALUE data FROM entropy_interaction
             WHERE ($project=NULL OR data.project_id=$project) AND ($card=NULL OR data.card_id=$card)
             AND ($sid=NULL OR data.session_id=$sid) AND ($state=NULL OR data.state=$state) ORDER BY at, id",
            json!({"project":filter.project,"card":filter.card,"sid":filter.session,"state":filter.state}),
        )
    }

    fn resolve(
        &self,
        id: &str,
        state: State,
        summary: Option<&str>,
        prepare: PrepareAnswer<'_>,
    ) -> Result<Interaction, String> {
        let _guard = self.epoch.lock().map_err(|err| err.to_string())?;
        let item = self.db.transaction::<_, String>(|tx| {
            let mut item: Interaction = tx.get("entropy_interaction", id)?.ok_or("interaction not found")?;
            if item.state != State::Pending {
                return Err("interaction is not pending".into());
            }
            // The callback validates the answer and may save a credential in
            // the local secret store. Do not call it on a resolved item.
            let answer = prepare(&item)?;
            let at = Utc::now();
            item.answer = answer;
            item.state = state;
            item.summary = summary.map(str::to_owned);
            item.answered_at = Some(at);
            let updated: Option<String> = tx.value(
                "UPDATE ONLY type::record('entropy_interaction', $id) SET data=$item, resolved_at=$at
                 WHERE data.state='pending' RETURN VALUE data.id",
                json!({"id":id,"item":item,"at":time(at)}),
            )?;
            if updated.is_none() {
                return Err("interaction is not pending".into());
            }
            Ok(item)
        })?;
        self.changed.notify_all();
        Ok(item)
    }

    fn wait_in_run(
        &self,
        id: &str,
        timeout: Duration,
        cancel: Option<&crate::subagents::Cancellation>,
        on_heartbeat: Option<&dyn Fn()>,
    ) -> Result<Interaction, String> {
        let mut started = Instant::now();
        let mut last_heartbeat = Instant::now();
        let mut guard = self.epoch.lock().map_err(|err| err.to_string())?;
        loop {
            let item = self.get(id)?.ok_or("interaction not found")?;
            if item.state != State::Pending {
                return Ok(item);
            }
            if let Some(heartbeat) = on_heartbeat {
                if last_heartbeat.elapsed() >= WAIT_HEARTBEAT_INTERVAL {
                    drop(guard);
                    heartbeat();
                    last_heartbeat = Instant::now();
                    guard = self.epoch.lock().map_err(|err| err.to_string())?;
                    continue;
                }
            }
            if item.executing() {
                started = Instant::now();
                let wait_for = if on_heartbeat.is_some() {
                    Duration::from_millis(100)
                        .min(WAIT_HEARTBEAT_INTERVAL.saturating_sub(last_heartbeat.elapsed()))
                } else {
                    Duration::from_millis(100)
                };
                if !wait_for.is_zero() {
                    (guard, _) = self
                        .changed
                        .wait_timeout(guard, wait_for)
                        .map_err(|e| e.to_string())?;
                }
                continue;
            }
            if let Some(reason) = cancel.and_then(|token| token.reason()) {
                let expired: Option<String> = self.db.transaction::<_, String>(|tx| {
                    tx.value(
                    "UPDATE ONLY type::record('entropy_interaction', $id) SET data.state='expired'
                     WHERE data.state='pending' RETURN VALUE data.id",
                    json!({"id":id}),
                )
                })?;
                if expired.is_some() {
                    self.changed.notify_all();
                    return Err(reason.into());
                }
                continue;
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                let deferred: Option<Interaction> = self.db.transaction::<_, String>(|tx| {
                    tx.value(
                        "UPDATE ONLY type::record('entropy_interaction', $id) SET deferred=true
                     WHERE data.state='pending' RETURN VALUE data",
                        json!({"id":id}),
                    )
                })?;
                if let Some(item) = deferred {
                    return Ok(item);
                }
                continue;
            }
            let interval = if cancel.is_some() {
                Duration::from_millis(100)
            } else {
                Duration::from_secs(1)
            };
            let interval = if on_heartbeat.is_some() {
                interval.min(WAIT_HEARTBEAT_INTERVAL.saturating_sub(last_heartbeat.elapsed()))
            } else {
                interval
            };
            (guard, _) = self
                .changed
                .wait_timeout(guard, remaining.min(interval))
                .map_err(|e| e.to_string())?;
        }
    }

    fn defer(&self, id: &str) -> Result<(), String> {
        let _: Option<String> = self.db.transaction::<_, String>(|tx| {
            tx.value(
                "UPDATE ONLY type::record('entropy_interaction', $id) SET deferred=true
                 RETURN VALUE data.id",
                json!({"id":id}),
            )
        })?;
        Ok(())
    }

    fn deferred_answers(
        &self,
        project: &str,
        card: Option<&str>,
        session: Option<&str>,
    ) -> Result<Vec<Interaction>, String> {
        self.db.read().value(
            "SELECT VALUE data FROM entropy_interaction WHERE deferred AND data.state IN ['answered','declined']
             AND data.project_id=$project AND data.card_id=$card AND ($card!=NULL OR data.session_id=$sid)
             ORDER BY resolved_at, id", json!({"project":project,"card":card,"sid":session}),
        )
    }

    fn mark_delivered(&self, items: &[Interaction]) -> Result<(), String> {
        if items.is_empty() {
            return Ok(());
        }
        self.db.transaction(|tx| {
            tx.exec(
                "UPDATE entropy_interaction SET deferred=false WHERE data.id IN $ids RETURN NONE",
                json!({"ids":items.iter().map(|item| &item.id).collect::<Vec<_>>()}),
            )
        })
    }
}
