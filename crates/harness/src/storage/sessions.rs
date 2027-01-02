use super::*;
use crate::instructions::Instructions;
use crate::storage::surreal::{composite, take, time, Db, Failure, Query};
use serde_json::{json, Value};
use std::collections::HashSet;

const SESSION: &str = "entropy_session";
const INJECTION: &str = "entropy_injection";
const INSTRUCTIONS: &str = "entropy_session_instructions";
const VERIFICATION: &str = "entropy_session_verification";
const REWIND: &str = "entropy_session_rewind";
const EVIDENCE: &str = "entropy_session_evidence";
const CARD_LINK: &str = "entropy_session_card";
const CHILD: &str = "entropy_session_child";
const DELEGATION: &str = "entropy_session_delegation";

#[derive(Debug)]
pub(super) struct SurrealStorage {
    db: Db,
    cancels: Mutex<HashMap<String, Weak<SessionSignals>>>,
}

#[derive(Deserialize, Serialize)]
struct CardLink {
    sid: String,
    card: String,
    at: String,
    seq: i64,
}

#[derive(Deserialize, Serialize)]
struct Rewind {
    id: String,
    boundary: Option<i64>,
    plan: String,
}

#[derive(Deserialize)]
struct Message {
    seq: i64,
    at: DateTime<Utc>,
    role: String,
    text: String,
    rewind: Option<String>,
}

#[derive(Deserialize)]
struct DraftRow {
    data: Session,
    chat_draft: Option<String>,
}

impl From<Failure> for SessionError {
    fn from(error: Failure) -> Self {
        Self::Io(error.0)
    }
}

impl SurrealStorage {
    pub(super) fn new(db: Db) -> Self {
        Self {
            db,
            cancels: Mutex::new(HashMap::new()),
        }
    }

    fn draft_row(tx: &Query<'_>, id: &str, project: &str) -> Result<DraftRow, SessionError> {
        let row: Option<DraftRow> = tx
            .value(
                "SELECT data, chat_draft FROM ONLY type::record('entropy_session', $id)",
                json!({"id":id}),
            )
            .map_err(SessionError::Io)?;
        row.filter(|row| {
            row.data.project == project
                && row.data.parent_id.is_none()
                && row.data.card_id.is_none()
        })
        .ok_or_else(|| SessionError::NotFound(id.into()))
    }

    fn append_message(
        tx: &Query<'_>,
        sid: &str,
        role: &str,
        text: &str,
        at: DateTime<Utc>,
    ) -> Result<i64, SessionError> {
        let seq = tx.next("message").map_err(SessionError::Io)?;
        tx.exec(
            "LET $project = (SELECT VALUE data.project FROM ONLY type::record('entropy_session', $sid));
             CREATE ONLY type::record('entropy_transcript', $seq)
             SET seq=$seq, sid=$sid, project=$project, role=$role, text=$text, at=$at, rewind=NULL RETURN NONE;",
            json!({"seq":seq,"sid":sid,"role":role,"text":text,"at":at}),
        ).map_err(SessionError::Io)?;
        Ok(seq)
    }

    fn update_time(tx: &Query<'_>, id: &str, at: DateTime<Utc>) -> Result<(), SessionError> {
        tx.exec(
            "UPDATE ONLY type::record('entropy_session', $id)
             SET data.updated_at=$at, updated=$updated RETURN NONE",
            json!({"id":id,"at":at,"updated":time(at)}),
        )
        .map_err(SessionError::Io)
    }

    fn link_in(
        tx: &Query<'_>,
        card: &str,
        sid: &str,
        at: DateTime<Utc>,
    ) -> Result<(), SessionError> {
        if tx
            .get::<CardLink>(CARD_LINK, sid)
            .map_err(SessionError::Io)?
            .is_none()
        {
            let link = CardLink {
                sid: sid.into(),
                card: card.into(),
                at: time(at),
                seq: tx.next(CARD_LINK).map_err(SessionError::Io)?,
            };
            tx.create(CARD_LINK, sid, &link).map_err(SessionError::Io)?;
            tx.exec("UPDATE ONLY type::record('entropy_session', $sid) SET data.card_id=$card, linked_at=$at, linked_seq=$seq RETURN NONE",
                json!({"sid":sid,"card":card,"at":link.at,"seq":link.seq})).map_err(SessionError::Io)?;
        }
        Ok(())
    }

    fn links(tx: &Query<'_>, card: &str) -> Result<Vec<CardLink>, SessionError> {
        tx.value(
            "SELECT VALUE data FROM entropy_session_card WHERE data.card=$card ORDER BY data.at DESC, data.seq DESC",
            json!({"card":card}),
        ).map_err(SessionError::Io)
    }

    fn read_injections(tx: &Query<'_>, sid: &str) -> Result<Vec<Injection>, SessionError> {
        tx.value(
            "SELECT VALUE data FROM entropy_injection WHERE data.session_id=$sid ORDER BY position",
            json!({"sid":sid}),
        )
        .map_err(SessionError::Io)
    }

    fn add_injection(tx: &Query<'_>, item: &Injection) -> Result<(), SessionError> {
        let position = tx.next(INJECTION).map_err(SessionError::Io)?;
        tx.exec(
            "CREATE ONLY type::record('entropy_injection', $id) SET position=$pos, data=$data RETURN NONE",
            json!({"id":item.id,"pos":position,"data":item}),
        ).map_err(SessionError::Io)
    }

    fn has_steer(tx: &Query<'_>, sid: &str) -> bool {
        tx.value::<Vec<String>>(
            "SELECT VALUE data.id FROM entropy_injection
             WHERE data.session_id=$sid AND data.kind='steer' AND data.state='pending' LIMIT 1",
            json!({"sid":sid}),
        )
        .is_ok_and(|found| !found.is_empty())
    }
}

impl SessionStorage for SurrealStorage {
    fn switch_profile(&self, id: &str, agent: &str, profile: &str) -> Result<(), SessionError> {
        self.db.transaction(|tx| {
            let current: Option<Session> = tx.get(SESSION, id).map_err(SessionError::Io)?;
            let latest: Vec<i64> = tx.value(
                "SELECT VALUE seq FROM entropy_transcript WHERE sid=$id ORDER BY seq DESC LIMIT 1",
                json!({"id":id}),
            ).map_err(SessionError::Io)?;
            if current.is_none_or(|session| session.parent_id.is_some() || session.card_id.is_some()
                || (session.status == SessionStatus::Running && !latest.is_empty())) {
                return Err(SessionError::Io("Only an idle chat can switch profiles.".into()));
            }
            let now = Utc::now();
            tx.exec(
                "UPDATE ONLY type::record('entropy_session', $id)
                    SET data.profile_id=$profile, data.agent=$agent, data.updated_at=$at, updated=$updated RETURN NONE;
                 DELETE ONLY type::record('entropy_session_instructions', $id) RETURN NONE;",
                json!({"id":id,"profile":profile,"agent":agent,"at":now,"updated":time(now)}),
            ).map_err(SessionError::Io)?;
            tx.upsert(EVIDENCE, id, &latest.first().copied().unwrap_or(0)).map_err(SessionError::Io)
        })
    }

    fn profile_boundary(&self, id: &str) -> Result<i64, SessionError> {
        self.db.transaction(|tx| {
            tx.get(EVIDENCE, id)
                .map(|boundary| boundary.unwrap_or(0_i64))
                .map_err(SessionError::Io)
        })
    }

    fn operator_evidence(
        &self,
        project: &str,
        profile: &str,
        id: &str,
    ) -> Result<Vec<(i64, String)>, String> {
        self.db.transaction(|tx| {
            let item: Option<Session> = tx.get(SESSION, id)?;
            if item.is_none_or(|s| s.project != project || s.profile_id != profile || s.parent_id.is_some() || s.card_id.is_some()) {
                return Err("Choose an operator session in this profile.".into());
            }
            let boundary = tx.get(EVIDENCE, id)?.unwrap_or(0_i64);
            let rows: Vec<Message> = tx.value(
                "SELECT seq, at, role, text, rewind FROM entropy_transcript
                 WHERE sid=$id AND seq>$boundary AND role IN ['user','queued','steer'] AND rewind=NULL
                 ORDER BY seq DESC LIMIT 5",
                json!({"id":id,"boundary":boundary}),
            )?;
            Ok(rows.into_iter().rev().map(|row| {
                (row.seq, crate::traces::TraceStore::redact(&row.text).chars().take(500).collect())
            }).collect())
        })
    }

    fn create_session(
        &self,
        agent: &str,
        project: &str,
        goal: &str,
        profile: &str,
        kind: NewSession<'_>,
    ) -> Result<(Session, Option<i64>), SessionError> {
        let (parent, card) = kind.links();
        self.db.transaction(|tx| {
            if let Some((parent_id, ..)) = parent {
                let parent: Session = tx.get(SESSION, parent_id).map_err(SessionError::Io)?
                    .ok_or_else(|| SessionError::NotFound(parent_id.into()))?;
                if parent.status == SessionStatus::Stopped {
                    return Err(SessionError::Stopped(parent_id.into()));
                }
                let running: Vec<usize> = tx.value(
                    "SELECT VALUE count() FROM entropy_session WHERE data.parent_id=$pid AND data.status='running' GROUP ALL",
                    json!({"pid":parent_id}),
                ).map_err(SessionError::Io)?;
                if running.first().copied().unwrap_or(0) >= crate::subagents::MAX_RUNNING as usize {
                    return Err(SessionError::Io(format!("at most {} subagents can run per parent", crate::subagents::MAX_RUNNING)));
                }
            }
            let now = Utc::now();
            let session = Session {
                id: kind.new_id(), parent_id: parent.map(|(id, ..)| id.into()),
                card_id: card.map(str::to_owned), agent: agent.into(), project: project.into(),
                profile_id: profile.into(), goal: goal.into(), title: None, status: SessionStatus::Running,
                created_at: now, updated_at: now,
            };
            let seq = tx.next(SESSION).map_err(SessionError::Io)?;
            tx.exec(
                "CREATE ONLY type::record('entropy_session', $id) SET data=$data, updated=$at, seq=$seq RETURN NONE",
                json!({"id":session.id,"data":session,"at":time(now),"seq":seq}),
            ).map_err(SessionError::Io)?;
            if let Some(card) = card {
                Self::link_in(tx, card, &session.id, now)?;
            }
            let index = parent.map(|(id, call_id, description)| {
                let text = json!({
                    "id":call_id,"session_id":session.id,"agent":agent,"description":description,
                    "status":"running","result_excerpt":"",
                }).to_string();
                Self::append_message(tx, id, "subagent", &text, now)
            }).transpose()?;
            Ok((session, index))
        })
    }

    fn get(&self, id: &str) -> Result<Option<Session>, SessionError> {
        self.db.read().get(SESSION, id).map_err(SessionError::Io)
    }

    fn chat_draft(&self, id: &str, project: &str) -> Result<Option<String>, SessionError> {
        Ok(Self::draft_row(&self.db.read(), id, project)?.chat_draft)
    }

    fn set_chat_draft(
        &self,
        id: &str,
        project: &str,
        text: Option<&str>,
        expected: Option<Option<&str>>,
    ) -> Result<bool, SessionError> {
        self.db.transaction(|tx| {
            let row = Self::draft_row(tx, id, project)?;
            // The guard holds when it is absent (unconditional), when no draft
            // is stored, or when the stored draft matches the expected text.
            let held = match expected {
                None => true,
                Some(None) => row.chat_draft.is_none(),
                Some(Some(text)) => match row.chat_draft.as_deref() {
                    None => true,
                    Some(draft) => draft == text,
                },
            };
            if !held {
                return Ok(false);
            }
            // Store alongside the session, but outside the public session data.
            tx.exec(
                "UPDATE ONLY type::record('entropy_session', $id) SET chat_draft=$text RETURN NONE",
                json!({"id":id,"text":text}),
            )
            .map_err(SessionError::Io)?;
            Ok(true)
        })
    }

    fn set_title(&self, id: &str, title: &str) -> Result<(), SessionError> {
        self.db.transaction(|tx| {
            let mut session: Session = tx
                .get(SESSION, id)
                .map_err(SessionError::Io)?
                .ok_or_else(|| SessionError::NotFound(id.into()))?;
            if session.title.is_some() {
                return Ok(());
            }
            session.title = Some(title.to_string());
            tx.exec(
                "UPDATE ONLY type::record('entropy_session', $id) SET data=$data RETURN NONE",
                json!({"id":id,"data":session}),
            )
            .map_err(SessionError::Io)?;
            Ok(())
        })
    }

    fn list(&self, project: Option<&str>) -> Result<Vec<Session>, SessionError> {
        let query = match project {
            Some(_) => {
                "SELECT VALUE data FROM entropy_session WHERE data.project=$project ORDER BY seq"
            }
            None => "SELECT VALUE data FROM entropy_session ORDER BY seq",
        };
        self.db
            .read()
            .value(query, json!({"project":project}))
            .map_err(SessionError::Io)
    }

    /// One grouped read for every project. SurrealDB returns a bounded
    /// projection; the grouping itself stays in Rust so the query cannot
    /// drift with GROUP BY support across server versions.
    fn project_activity(&self) -> Result<Vec<ProjectActivity>, SessionError> {
        #[derive(Deserialize)]
        struct Row {
            project: String,
            status: SessionStatus,
            updated_at: DateTime<Utc>,
        }
        let rows: Vec<Row> = self
            .db
            .read()
            .value(
                "SELECT VALUE { project: data.project, status: data.status, updated_at: data.updated_at }
                 FROM entropy_session",
                json!({}),
            )
            .map_err(SessionError::Io)?;
        let mut grouped: HashMap<String, ProjectActivity> = HashMap::new();
        for row in rows {
            let entry = grouped
                .entry(row.project.clone())
                .or_insert_with(|| ProjectActivity {
                    project: row.project,
                    active: 0,
                    last_activity: None,
                });
            if matches!(row.status, SessionStatus::Running | SessionStatus::Waiting) {
                entry.active += 1;
            }
            entry.last_activity = Some(
                entry
                    .last_activity
                    .map_or(row.updated_at, |best| best.max(row.updated_at)),
            );
        }
        let mut out: Vec<ProjectActivity> = grouped.into_values().collect();
        out.sort_by(|a, b| a.project.cmp(&b.project));
        Ok(out)
    }

    fn set_status(&self, id: &str, status: SessionStatus) -> Result<(), SessionError> {
        if status == SessionStatus::Stopped {
            return self.stop_with_injection(id, None, None);
        }
        self.db.transaction(|tx| {
            let row: Option<Session> = tx.get(SESSION, id).map_err(SessionError::Io)?;
            let row = row.ok_or_else(|| SessionError::NotFound(id.into()))?;
            if row.status == SessionStatus::Stopped {
                return Ok(());
            }
            let at = Utc::now();
            tx.exec(
                "UPDATE ONLY type::record('entropy_session', $id) SET data.status=$status, data.updated_at=$at, updated=$updated RETURN NONE",
                json!({"id":id,"status":status,"at":at,"updated":time(at)}),
            ).map_err(SessionError::Io)
        })
    }

    fn fail_running(&self, id: &str) -> Result<(), SessionError> {
        self.db.transaction(|tx| {
            let at = Utc::now();
            tx.exec(
                "UPDATE ONLY type::record('entropy_session', $id) SET data.status='failed', data.updated_at=$at, updated=$updated
                 WHERE data.status='running' RETURN NONE",
                json!({"id":id,"at":at,"updated":time(at)}),
            ).map_err(SessionError::Io)
        })
    }

    fn resume_stopped(&self, id: &str) -> Result<(), SessionError> {
        let mut cancels = self
            .cancels
            .lock()
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let changed: Option<String> = self.db.transaction(|tx| {
            let at = Utc::now();
            tx.value(
                "UPDATE ONLY type::record('entropy_session', $id)
                 SET data.status='running', data.updated_at=$at, updated=$updated
                 WHERE data.status='stopped' AND data.parent_id=NULL AND (data.card_id ?? NULL)=NULL RETURN VALUE data.id",
                json!({"id":id,"at":at,"updated":time(at)}),
            ).map_err(SessionError::Io)
        })?;
        if changed.is_some() {
            cancels.remove(id);
        }
        Ok(())
    }

    fn stop_with_injection(
        &self,
        id: &str,
        project: Option<&str>,
        injection: Option<&Injection>,
    ) -> Result<(), SessionError> {
        let cancels = self
            .cancels
            .lock()
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let stopped = self.db.transaction(|tx| {
            let root: Option<Session> = tx.get(SESSION, id).map_err(SessionError::Io)?;
            if root.is_none_or(|r| project.is_some_and(|project| project != r.project)) {
                return Err(SessionError::NotFound(id.into()));
            }
            let mut family = HashSet::from([id.to_owned()]);
            let mut frontier = vec![id.to_owned()];
            while !frontier.is_empty() {
                let children: Vec<String> = tx.value(
                    "SELECT VALUE data.id FROM entropy_session WHERE data.parent_id IN $frontier",
                    json!({"frontier":frontier}),
                ).map_err(SessionError::Io)?;
                frontier = children.into_iter().filter(|s| family.insert(s.clone())).collect();
            }
            let now = Utc::now();
            let stopped: Vec<String> = tx.value(
                "UPDATE entropy_session SET data.status='stopped', data.updated_at=$at, updated=$updated
                 WHERE data.id IN $family AND (data.id=$id OR data.status IN ['running','waiting']) RETURN VALUE data.id",
                json!({"family":family,"id":id,"at":now,"updated":time(now)}),
            ).map_err(SessionError::Io)?;
            if let Some(item) = injection {
                tx.exec(
                    "UPDATE ONLY type::record('entropy_injection', $id)
                     SET data.state='delivered', data.delivered_at=$at RETURN NONE",
                    json!({"id":item.id,"at":now}),
                ).map_err(SessionError::Io)?;
            }
            tx.exec(
                "UPDATE entropy_injection SET data.state='rejected'
                 WHERE data.session_id IN $stopped AND data.state='pending' RETURN NONE",
                json!({"stopped":stopped}),
            ).map_err(SessionError::Io)?;
            Ok(stopped)
        })?;
        for id in stopped {
            if let Some(signal) = cancels.get(&id).and_then(Weak::upgrade) {
                signal.stopped.store(true, Ordering::Release);
            }
        }
        Ok(())
    }

    fn cancellation(&self, id: &str) -> Arc<SessionSignals> {
        let Ok(mut cancels) = self.cancels.lock() else {
            return Arc::new(SessionSignals {
                stopped: AtomicBool::new(true),
                ..Default::default()
            });
        };
        cancels.retain(|_, token| token.strong_count() > 0);
        if let Some(signal) = cancels.get(id).and_then(Weak::upgrade) {
            return signal;
        }
        let signal = Arc::new(SessionSignals {
            stopped: AtomicBool::new(
                self.get(id)
                    .ok()
                    .flatten()
                    .is_none_or(|s| s.status == SessionStatus::Stopped),
            ),
            steering: AtomicBool::new(Self::has_steer(&self.db.read(), id)),
            ..Default::default()
        });
        cancels.insert(id.into(), Arc::downgrade(&signal));
        signal
    }

    fn append(&self, id: &str, role: &str, text: &str) -> Result<(), SessionError> {
        self.db.transaction(|tx| {
            let now = Utc::now();
            Self::append_message(tx, id, role, text, now)?;
            Self::update_time(tx, id, now)
        })
    }

    fn record_verification(&self, id: &str, payload: &Value) -> Result<(), SessionError> {
        self.db
            .read()
            .upsert(VERIFICATION, id, &payload.to_string())
            .map_err(SessionError::Io)
    }

    fn verification(&self, id: &str) -> Result<Option<Value>, SessionError> {
        self.db
            .read()
            .get::<String>(VERIFICATION, id)
            .map_err(SessionError::Io)?
            .map(|raw| serde_json::from_str(&raw).map_err(|e| SessionError::Io(e.to_string())))
            .transpose()
    }

    fn finish_subagent(
        &self,
        parent: &str,
        index: i64,
        text: &str,
        child: &Session,
        thinking: &str,
        instructions: Option<&Instructions>,
        next_status: Option<SessionStatus>,
    ) -> Result<(), SessionError> {
        let label = match next_status {
            Some(SessionStatus::Failed) => Some("failed"),
            Some(SessionStatus::Waiting) => Some("waiting"),
            Some(status) => {
                return Err(SessionError::Io(format!(
                    "unexpected subagent finish status: {status:?}"
                )))
            }
            None => None,
        };
        self.db.transaction(|tx| {
            let changed: Option<i64> = tx.value(
                "UPDATE ONLY type::record('entropy_transcript', $seq) SET text=$text
                 WHERE sid=$pid AND role='subagent' RETURN VALUE seq",
                json!({"seq":index,"pid":parent,"text":text}),
            ).map_err(SessionError::Io)?;
            if changed.is_none() {
                return Err(SessionError::Io("subagent transcript entry is missing".into()));
            }
            let now = Utc::now();
            Self::update_time(tx, parent, now)?;
            if label.is_some() || !thinking.is_empty() {
                tx.exec(
                    "UPDATE ONLY type::record('entropy_session', $id)
                     SET data.updated_at=$at, updated=$updated,
                     data.status=(IF $label != NULL AND data.status='running' THEN $label ELSE data.status END)
                     RETURN NONE",
                    json!({"id":child.id,"at":now,"updated":time(now),"label":label}),
                ).map_err(SessionError::Io)?;
            }
            if !thinking.is_empty() {
                Self::append_message(tx, &child.id, "thinking", thinking, now)?;
            }
            if let Some(instructions) = instructions {
                tx.upsert(INSTRUCTIONS, &child.id, instructions).map_err(SessionError::Io)?;
            }
            Ok(())
        })
    }

    fn instructions(&self, id: &str) -> Result<Option<Instructions>, String> {
        self.db.read().get(INSTRUCTIONS, id)
    }

    fn save_instructions(&self, id: &str, instructions: &Instructions) -> Result<(), String> {
        self.db.read().upsert(INSTRUCTIONS, id, instructions)
    }

    fn append_chat_user(
        &self,
        id: &str,
        text: &str,
        ids: &[&str],
        consume_draft: bool,
    ) -> Result<i64, SessionError> {
        self.db.transaction(|tx| {
            let now = Utc::now();
            let index = Self::append_message(tx, id, "user", text, now)?;
            if !ids.is_empty() {
                Self::append_message(tx, id, "attachments", &json!({"ids":ids}).to_string(), now)?;
            }
            tx.exec(
                "DELETE ONLY type::record('entropy_session_rewind', $id) RETURN NONE",
                json!({"id":id}),
            )
            .map_err(SessionError::Io)?;
            if consume_draft {
                tx.exec(
                    "UPDATE ONLY type::record('entropy_session', $id)
                     SET chat_draft=NULL WHERE chat_draft=$text RETURN NONE",
                    json!({"id":id,"text":text}),
                )
                .map_err(|_| SessionError::Io("could not consume chat draft".into()))?;
            }
            Self::update_time(tx, id, now)?;
            Ok(index)
        })
    }

    fn rewind(&self, session: &str) -> Result<Option<(String, Option<i64>, String)>, SessionError> {
        self.db
            .read()
            .get::<Rewind>(REWIND, session)
            .map(|row| row.map(|row| (row.id, row.boundary, row.plan)))
            .map_err(SessionError::Io)
    }

    fn mark_reverted(
        &self,
        session: &str,
        id: &str,
        boundary: Option<i64>,
        plan: &str,
    ) -> Result<(), SessionError> {
        self.db.transaction(|tx| {
            if let Some(boundary) = boundary {
                tx.exec(
                    "UPDATE entropy_transcript SET rewind=$rewind WHERE sid=$sid AND seq>=$boundary AND rewind=NULL RETURN NONE",
                    json!({"sid":session,"rewind":id,"boundary":boundary}),
                ).map_err(SessionError::Io)?;
            }
            tx.upsert(REWIND, session, &Rewind { id:id.into(), boundary, plan:plan.into() }).map_err(SessionError::Io)?;
            Self::update_time(tx, session, Utc::now())
        })
    }

    fn mark_redone(&self, session: &str, id: &str) -> Result<(), SessionError> {
        self.db.transaction(|tx| {
            tx.exec(
                "UPDATE entropy_transcript SET rewind=NULL WHERE sid=$sid AND rewind=$rewind RETURN NONE;
                 DELETE ONLY type::record('entropy_session_rewind', $sid) WHERE data.id=$rewind RETURN NONE;",
                json!({"sid":session,"rewind":id}),
            ).map_err(SessionError::Io)?;
            Self::update_time(tx, session, Utc::now())
        })
    }

    fn link_card(&self, card_id: &str, session_id: &str) -> Result<(), SessionError> {
        self.db
            .transaction(|tx| Self::link_in(tx, card_id, session_id, Utc::now()))
    }

    fn card_for_session(&self, session_id: &str) -> Result<Option<String>, SessionError> {
        self.db
            .read()
            .get::<CardLink>(CARD_LINK, session_id)
            .map(|r| r.map(|link| link.card))
            .map_err(SessionError::Io)
    }

    fn card_sessions(&self, card_id: &str) -> Result<Vec<String>, SessionError> {
        self.db
            .read()
            .value(
                "SELECT VALUE data.id FROM entropy_session
             WHERE data.card_id=$card AND data.parent_id=NULL
             ORDER BY linked_at DESC, linked_seq DESC",
                json!({"card":card_id}),
            )
            .map_err(SessionError::Io)
    }

    fn put_child_card(
        &self,
        parent: &str,
        child: &crate::board::Card,
        text: &str,
    ) -> Result<(), SessionError> {
        self.db.transaction(|tx| {
            let existing: Option<i64> = tx.get(CHILD, &child.id).map_err(SessionError::Io)?;
            if let Some(seq) = existing {
                tx.exec("UPDATE ONLY type::record('entropy_transcript', $seq) SET text=$text WHERE text!=$text RETURN NONE",
                    json!({"seq":seq,"text":text})).map_err(SessionError::Io)?;
            } else {
                let created = time(child.created_at);
                let mut selected: Option<CardLink> = None;
                for row in Self::links(tx, parent)? {
                    let candidate: Option<Session> = tx.get(SESSION, &row.sid).map_err(SessionError::Io)?;
                    if !candidate.is_some_and(|s| s.project == child.project_id && s.parent_id.is_none()) {
                        continue;
                    }
                    let order = |link: &CardLink| {
                        if link.at <= created { (0, -link.seq) } else { (1, link.seq) }
                    };
                    if selected.as_ref().is_none_or(|old| order(&row) < order(old)) {
                        selected = Some(row);
                    }
                }
                if let Some(link) = selected {
                    let seq = Self::append_message(tx, &link.sid, "child_card", text, child.created_at)?;
                    tx.create(CHILD, &child.id, &seq).map_err(SessionError::Io)?;
                }
            }
            tx.exec(
                "LET $entries = (SELECT VALUE data.seq FROM entropy_session_delegation WHERE data.card=$card);
                 UPDATE entropy_transcript SET text=$text WHERE seq IN $entries AND text!=$text RETURN NONE;",
                json!({"card":child.id,"text":text}),
            ).map_err(SessionError::Io)
        })
    }

    fn link_delegation_chat(
        &self,
        parent: &str,
        session: &str,
        children: &[Value],
    ) -> Result<(), SessionError> {
        self.db.transaction(|tx| {
            for child in children {
                let id = child["card_id"]
                    .as_str()
                    .ok_or_else(|| SessionError::Io("missing child card id".into()))?;
                let key = composite(&[session, id]);
                if tx
                    .get::<Value>(DELEGATION, &key)
                    .map_err(SessionError::Io)?
                    .is_none()
                {
                    let text = crate::delegation::transcript_entry(child).to_string();
                    let seq = Self::append_message(tx, session, "child_card", &text, Utc::now())?;
                    tx.create(
                        DELEGATION,
                        &key,
                        &json!({"parent_id":parent,"card":id,"sid":session,"seq":seq}),
                    )
                    .map_err(SessionError::Io)?;
                }
            }
            Ok(())
        })
    }

    fn last_assistant(&self, id: &str) -> Result<Option<String>, SessionError> {
        self.db.read().value::<Vec<String>>(
            "SELECT VALUE text FROM entropy_transcript WHERE sid=$sid AND role='assistant' AND rewind=NULL ORDER BY seq DESC LIMIT 1",
            json!({"sid":id}),
        ).map(|rows| rows.into_iter().next()).map_err(SessionError::Io)
    }

    fn delegation_parents(&self, id: &str) -> Result<Vec<String>, SessionError> {
        self.db.read().value(
            "SELECT VALUE data.parent_id FROM entropy_session_delegation WHERE data.sid=$sid GROUP BY data.parent_id",
            json!({"sid":id}),
        ).map_err(SessionError::Io)
    }

    fn recorded_transcript(&self, id: &str) -> Result<Vec<TranscriptEntry>, SessionError> {
        let mut rows = self
            .db
            .read()
            .run(
                "BEGIN;
             SELECT seq, at, role, text, rewind FROM entropy_transcript WHERE sid=$sid ORDER BY seq;
             SELECT VALUE data.id FROM ONLY type::record('entropy_session_rewind', $sid);
             COMMIT;",
                json!({"sid":id}),
            )
            .map_err(SessionError::Io)?;
        let messages: Vec<Message> = take(&mut rows, 1).map_err(SessionError::Io)?;
        let rewind: Option<String> = take(&mut rows, 2).map_err(SessionError::Io)?;
        Ok(messages
            .into_iter()
            .map(|row| TranscriptEntry {
                index: row.seq,
                at: row.at,
                role: row.role,
                text: row.text,
                reverted: row.rewind.is_some(),
                redoable: row.rewind.is_some() && row.rewind == rewind,
            })
            .collect())
    }

    fn notices(&self, id: &str) -> Result<Vec<(DateTime<Utc>, String)>, SessionError> {
        #[derive(Deserialize)]
        struct Row {
            at: DateTime<Utc>,
            text: String,
        }
        let rows: Vec<Row> = self
            .db
            .read()
            .value(
                "SELECT at, text, seq FROM entropy_transcript
                 WHERE sid=$sid AND role='harness_notice' AND rewind=NULL ORDER BY seq",
                json!({"sid":id}),
            )
            .map_err(SessionError::Io)?;
        Ok(rows.into_iter().map(|row| (row.at, row.text)).collect())
    }

    fn card_compactions(
        &self,
        project: &str,
    ) -> Result<BTreeMap<String, CardCompactions>, SessionError> {
        #[derive(Deserialize)]
        struct Count {
            sid: String,
            n: u64,
        }
        let mut rows = self
            .db
            .read()
            .run(
                "BEGIN;
                 SELECT sid, count() AS n FROM entropy_transcript
                 WHERE project=$project AND role='harness_notice' AND rewind=NULL
                   AND string::contains(text, '\"kind\":\"compaction\"') GROUP BY sid;
                 SELECT VALUE data FROM entropy_session WHERE data.project=$project;
                 COMMIT;",
                json!({"project":project}),
            )
            .map_err(SessionError::Io)?;
        let counts: Vec<Count> = take(&mut rows, 1).map_err(SessionError::Io)?;
        let sessions: Vec<Session> = take(&mut rows, 2).map_err(SessionError::Io)?;
        let sessions: HashMap<&str, &Session> = sessions
            .iter()
            .map(|session| (session.id.as_str(), session))
            .collect();
        let mut runs = HashMap::<(&str, &str), u64>::new();
        for row in &counts {
            let Some(mut run) = sessions.get(row.sid.as_str()) else {
                continue;
            };
            let Some(card) = run.card_id.as_deref() else {
                continue;
            };
            while let Some(parent) = run.parent_id.as_deref().and_then(|id| sessions.get(id)) {
                run = parent;
            }
            *runs.entry((card, &run.id)).or_default() += row.n;
        }
        let mut out = BTreeMap::<String, CardCompactions>::new();
        for ((card, run), count) in runs {
            let entry = out.entry(card.into()).or_default();
            entry.total += count;
            entry.runs.push(RunCompactions {
                session_id: run.into(),
                started_at: sessions[run].created_at,
                count,
            });
        }
        for card in out.values_mut() {
            card.runs
                .sort_by(|a, b| (a.started_at, &a.session_id).cmp(&(b.started_at, &b.session_id)));
        }
        Ok(out)
    }

    #[cfg(target_os = "linux")]
    fn recent_shell_commands(&self, id: &str, terminal: &str) -> Result<Vec<String>, SessionError> {
        let rows: Vec<String> = self.db.read().value(
            "SELECT VALUE text FROM entropy_transcript WHERE sid=$sid AND role='tool' AND rewind=NULL ORDER BY seq DESC",
            json!({"sid":id}),
        ).map_err(SessionError::Io)?;
        let mut commands: Vec<_> = rows
            .into_iter()
            .filter_map(|raw| {
                let row: Value = serde_json::from_str(&raw).ok()?;
                let args = &row["arguments"];
                if row["name"] != "managed_shell"
                    || args["terminal"].as_str().unwrap_or("default") != terminal
                {
                    return None;
                }
                let text = args["command"].as_str()?;
                Some(if args.get("secret_env").is_some() {
                    "[REDACTED command]".into()
                } else {
                    crate::terminal::redact(&text.chars().take(240).collect::<String>(), &[])
                })
            })
            .take(8)
            .collect();
        commands.reverse();
        Ok(commands)
    }

    fn inject(
        &self,
        session_id: &str,
        kind: InjectionKind,
        text: &str,
    ) -> Result<Injection, SessionError> {
        let cancels = self
            .cancels
            .lock()
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let item = self.db.transaction(|tx| {
            let current: Session = tx
                .get(SESSION, session_id)
                .map_err(SessionError::Io)?
                .ok_or_else(|| SessionError::NotFound(session_id.into()))?;
            if kind != InjectionKind::Stop
                && !matches!(
                    current.status,
                    SessionStatus::Running | SessionStatus::Waiting
                )
            {
                return Err(SessionError::Io("the session is not active".into()));
            }
            let item = Injection {
                id: format!("inj-{}", Uuid::new_v4()),
                session_id: session_id.into(),
                kind,
                text: text.into(),
                source: None,
                state: InjectionState::Pending,
                created_at: Utc::now(),
                delivered_at: None,
                message_index: None,
            };
            Self::add_injection(tx, &item)?;
            Ok(item)
        })?;
        if kind == InjectionKind::Steer {
            if let Some(token) = cancels.get(session_id).and_then(Weak::upgrade) {
                token.steering.store(true, Ordering::Release);
                token.generation.fetch_add(1, Ordering::Release);
            }
        }
        Ok(item)
    }

    fn queue_forge_event(
        &self,
        card: &str,
        event: &str,
        running: bool,
        text: &str,
    ) -> Result<bool, SessionError> {
        self.db.transaction(|tx| {
            let id = format!("forge-{event}");
            let existing = tx
                .get::<Injection>(INJECTION, &id)
                .map_err(SessionError::Io)?
                .is_some();
            if existing || !running {
                return Ok(existing);
            }
            for link in Self::links(tx, card)? {
                let session: Option<Session> =
                    tx.get(SESSION, &link.sid).map_err(SessionError::Io)?;
                if !session.is_some_and(|s| {
                    s.parent_id.is_none()
                        && matches!(s.status, SessionStatus::Running | SessionStatus::Waiting)
                }) {
                    continue;
                }
                let item = Injection {
                    id,
                    session_id: link.sid,
                    kind: InjectionKind::Queue,
                    text: text.into(),
                    source: Some("forge_event".into()),
                    state: InjectionState::Pending,
                    created_at: Utc::now(),
                    delivered_at: None,
                    message_index: None,
                };
                Self::add_injection(tx, &item)?;
                return Ok(true);
            }
            Ok(false)
        })
    }

    fn injections(&self, session_id: &str) -> Result<Vec<Injection>, SessionError> {
        Self::read_injections(&self.db.read(), session_id)
    }

    fn update_queue(
        &self,
        session_id: &str,
        id: &str,
        text: Option<&str>,
        before: Option<Option<&str>>,
        cancel: bool,
    ) -> Result<(), SessionError> {
        self.db.transaction(|tx| {
            let mut queue: Vec<_> = Self::read_injections(tx, session_id)?.into_iter()
                .filter(|i| i.kind == InjectionKind::Queue && i.state == InjectionState::Pending)
                .map(|i| i.id).collect();
            let from = queue.iter().position(|item| item == id)
                .ok_or_else(|| SessionError::Io("the queued message is not pending".into()))?;
            if cancel {
                tx.exec("UPDATE ONLY type::record('entropy_injection', $id) SET data.state='rejected' RETURN NONE",
                    json!({"id":id})).map_err(SessionError::Io)?;
            }
            if let Some(text) = text {
                if id.starts_with("forge-") {
                    return Err(SessionError::Io("Forge event text cannot be edited".into()));
                }
                tx.exec("UPDATE ONLY type::record('entropy_injection', $id) SET data.text=$text RETURN NONE",
                    json!({"id":id,"text":text})).map_err(SessionError::Io)?;
            }
            if let Some(before) = before.filter(|before| *before != Some(id)) {
                let entry = queue.remove(from);
                let to = before.map(|key| {
                    queue.iter().position(|item| item == key).ok_or_else(|| SessionError::Io("the destination is not pending".into()))
                }).transpose()?.unwrap_or(queue.len());
                queue.insert(to, entry);
                for id in queue {
                    let position = tx.next(INJECTION).map_err(SessionError::Io)?;
                    tx.exec("UPDATE ONLY type::record('entropy_injection', $id) SET position=$pos RETURN NONE",
                        json!({"id":id,"pos":position})).map_err(SessionError::Io)?;
                }
            }
            Ok(())
        })
    }

    fn deliver_injection(
        &self,
        session_id: &str,
        kind: Option<InjectionKind>,
        transcript: bool,
        close_if_empty: bool,
        held: &[String],
    ) -> Result<Option<Injection>, SessionError> {
        let cancels = self
            .cancels
            .lock()
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let (delivered, has_steer) = self.db.transaction::<_, SessionError>(|tx| {
            let item = Self::read_injections(tx, session_id)?.into_iter()
                .filter(|item| item.state == InjectionState::Pending && kind.is_none_or(|kind| kind == item.kind)
                    && !held.contains(&item.id))
                .min_by_key(|item| match (transcript,item.kind) {
                    (false, _) | (_,InjectionKind::Stop) => 0,
                    (_,InjectionKind::Steer) => 1,
                    (_,InjectionKind::Queue) => 2,
                });
            let at = Utc::now();
            let Some(mut item) = item else {
                if close_if_empty {
                    tx.exec(
                        "UPDATE ONLY type::record('entropy_session', $sid)
                         SET data.status='completed', data.updated_at=$at, updated=$updated WHERE data.status='running' RETURN NONE",
                        json!({"sid":session_id,"at":at,"updated":time(at)}),
                    ).map_err(SessionError::Io)?;
                }
                return Ok((None,None));
            };
            tx.exec("UPDATE ONLY type::record('entropy_injection', $id) SET data.state='delivered', data.delivered_at=$at RETURN NONE",
                json!({"id":item.id,"at":at})).map_err(SessionError::Io)?;
            if transcript && item.kind != InjectionKind::Stop {
                let role = if item.source.is_some() { "forge_event" }
                    else if item.kind == InjectionKind::Steer { "steer" } else { "queued" };
                item.message_index = Some(Self::append_message(tx, session_id, role, &item.text, at)?);
                tx.exec("DELETE ONLY type::record('entropy_session_rewind', $sid) RETURN NONE",
                    json!({"sid":session_id})).map_err(SessionError::Io)?;
            }
            item.state = InjectionState::Delivered;
            item.delivered_at = Some(at);
            let steer = (item.kind == InjectionKind::Steer).then(|| Self::has_steer(tx, session_id));
            Ok((Some(item),steer))
        })?;
        if let (Some(steer), Some(token)) =
            (has_steer, cancels.get(session_id).and_then(Weak::upgrade))
        {
            token.steering.store(steer, Ordering::Release);
        }
        Ok(delivered)
    }

    fn search_page(
        &self,
        project: &str,
        needle: &str,
        page: Option<SessionSearchPage>,
    ) -> Result<Vec<Session>, SessionError> {
        // Preserve SQLite LIKE's ASCII-only case fold and % / _ wildcards.
        // Ties break on id so the cursor order is total and pages never skip
        // or repeat, matching the SQLite backend row for row.
        let mut pattern = String::from("(?s)");
        for ch in needle.chars() {
            if ch.is_ascii_alphabetic() {
                pattern.extend(['[', ch.to_ascii_lowercase(), ch.to_ascii_uppercase(), ']']);
            } else {
                match ch {
                    '%' => pattern.push_str(".*"),
                    '_' => pattern.push('.'),
                    c => {
                        if r"\.^$|?*+()[]{}".contains(c) {
                            pattern.push('\\');
                        }
                        pattern.push(c);
                    }
                }
            }
        }
        // The continuation is exclusive: only rows sorting strictly after the
        // last loaded (updated_at, id) continue the page.
        let (gate, mut params) = match &page {
            Some(SessionSearchPage {
                before: Some(cursor),
                ..
            }) => (
                " AND (updated < $bat OR (updated = $bat AND id < type::record('entropy_session', $bid)))",
                json!({"bat": time(cursor.at), "bid": cursor.id}),
            ),
            _ => ("", json!({})),
        };
        let limit = match &page {
            Some(SessionSearchPage { limit, .. }) => format!(" LIMIT {limit}"),
            None => String::new(),
        };
        params["project"] = json!(project);
        params["pattern"] = json!(pattern);
        let mut rows = self
            .db
            .read()
            .run(
                &format!(
                    "LET $matches = (SELECT VALUE sid FROM entropy_transcript
                     WHERE project=$project AND string::matches(text,<regex>$pattern) GROUP BY sid);
                 SELECT VALUE data FROM entropy_session WHERE data.project=$project
                     AND (data.id IN $matches OR string::matches(data.goal,<regex>$pattern)
                          OR string::matches(data.title ?? '',<regex>$pattern)){gate}
                     ORDER BY updated DESC, id DESC{limit};"
                ),
                params,
            )
            .map_err(SessionError::Io)?;
        take(&mut rows, 1).map_err(SessionError::Io)
    }
}
