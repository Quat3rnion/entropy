use super::*;

#[derive(Debug)]
pub(super) struct SqliteSessionRegistry {
    conn: Mutex<Connection>,
    cancels: Mutex<HashMap<String, Weak<SessionSignals>>>,
}

#[derive(Debug, Default)]
pub(crate) struct SessionSignals {
    pub stopped: AtomicBool,
    pub steering: AtomicBool,
    pub generation: AtomicU64,
}

impl SqliteSessionRegistry {
    pub(super) fn open_in_memory() -> Result<Self, SessionError> {
        Self::open(Path::new(":memory:"))
    }

    pub(super) fn open(path: &Path) -> Result<Self, SessionError> {
        let conn = Connection::open(path).map_err(|e| SessionError::Io(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             CREATE TABLE IF NOT EXISTS sessions (
                 id TEXT PRIMARY KEY, agent TEXT NOT NULL, project TEXT NOT NULL,
                 goal TEXT NOT NULL, status TEXT NOT NULL,
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL, parent_id TEXT,
                 profile_id TEXT NOT NULL DEFAULT 'general', chat_draft TEXT
             );
             CREATE TABLE IF NOT EXISTS transcript (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL,
                 at TEXT NOT NULL, role TEXT NOT NULL, text TEXT NOT NULL,
                 rewind_id TEXT
             );
             CREATE TABLE IF NOT EXISTS session_rewinds (
                 session_id TEXT PRIMARY KEY, id TEXT NOT NULL, boundary INTEGER,
                 plan TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS session_instructions (
                 session_id TEXT PRIMARY KEY, payload TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS session_verifications (
                 session_id TEXT PRIMARY KEY, payload TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS card_sessions (
                 card_id TEXT NOT NULL, session_id TEXT NOT NULL PRIMARY KEY,
                 created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS child_card_entries (
                 card_id TEXT PRIMARY KEY, transcript_id INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS delegation_chat_entries (
                 parent_id TEXT NOT NULL, session_id TEXT NOT NULL, card_id TEXT NOT NULL,
                 transcript_id INTEGER NOT NULL, PRIMARY KEY(session_id, card_id)
             );
             CREATE TABLE IF NOT EXISTS injections (
                 id TEXT PRIMARY KEY, session_id TEXT NOT NULL, kind TEXT NOT NULL,
                 text TEXT NOT NULL, state TEXT NOT NULL,
                 created_at TEXT NOT NULL, delivered_at TEXT
             );",
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        // A pre-M99 transcript does not identify which prior profile owned
        // each turn. Do not reassign its messages to its currently active one.
        let tx =
            rusqlite::Transaction::new_unchecked(&conn, rusqlite::TransactionBehavior::Immediate)
                .map_err(|e| SessionError::Io(e.to_string()))?;
        let had_evidence = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='operator_evidence_boundaries')",
            [], |row| row.get::<_, bool>(0),
        ).map_err(|e| SessionError::Io(e.to_string()))?;
        if !had_evidence {
            tx.execute_batch(
                "CREATE TABLE operator_evidence_boundaries (
                   session_id TEXT PRIMARY KEY, after_message INTEGER NOT NULL
                 );
                 INSERT INTO operator_evidence_boundaries
                 SELECT session_id,max(id) FROM transcript GROUP BY session_id;",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        if tx
            .query_row(
                "SELECT count(*) FROM pragma_table_info('sessions') WHERE name='chat_draft'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))?
            == 0
        {
            // Keep the draft on the session row so deletion cannot orphan it.
            tx.execute("ALTER TABLE sessions ADD COLUMN chat_draft TEXT", [])
                .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        tx.commit().map_err(|e| SessionError::Io(e.to_string()))?;
        if conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('sessions') WHERE name='profile_id'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))?
            == 0
        {
            conn.execute(
                "ALTER TABLE sessions ADD COLUMN profile_id TEXT NOT NULL DEFAULT 'general'",
                [],
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        if conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('injections') WHERE name='position'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))?
            == 0
        {
            conn.execute("ALTER TABLE injections ADD COLUMN position INTEGER", [])
                .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        let has_rewind = conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('transcript') WHERE name='rewind_id'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if has_rewind == 0 {
            conn.execute("ALTER TABLE transcript ADD COLUMN rewind_id TEXT", [])
                .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        if conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('sessions') WHERE name='parent_id'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))?
            == 0
        {
            conn.execute("ALTER TABLE sessions ADD COLUMN parent_id TEXT", [])
                .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        if conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('sessions') WHERE name='title'",
                [],
                |row| row.get::<_, u32>(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))?
            == 0
        {
            conn.execute("ALTER TABLE sessions ADD COLUMN title TEXT", [])
                .map_err(|e| SessionError::Io(e.to_string()))?;
        }
        conn.execute(
            "CREATE INDEX IF NOT EXISTS sessions_parent ON sessions (parent_id)",
            [],
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS sessions_project ON sessions (project)",
            [],
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS transcript_session ON transcript (session_id, id);
             CREATE INDEX IF NOT EXISTS transcript_notices ON transcript (session_id)
                 WHERE role = 'harness_notice';
             CREATE INDEX IF NOT EXISTS injections_session ON injections (session_id);
             CREATE INDEX IF NOT EXISTS card_sessions_card ON card_sessions (card_id);",
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        Ok(Self {
            conn: Mutex::new(conn),
            cancels: Mutex::new(HashMap::new()),
        })
    }

    pub(super) fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, SessionError> {
        // A transaction rolls back when a panic drops it, so a poisoned
        // connection stays usable.
        Ok(self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// The map holds weak tokens and each change is one call, so a panic
    /// cannot leave it half-updated.
    pub(super) fn cancel_tokens(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<String, Weak<SessionSignals>>> {
        self.cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn parse_session(row: &rusqlite::Row<'_>) -> Result<Session, rusqlite::Error> {
        let created: String = row.get(5)?;
        let updated: String = row.get(6)?;
        let status: String = row.get(4)?;
        Ok(Session {
            id: row.get(0)?,
            parent_id: row.get(7)?,
            card_id: row.get(8)?,
            agent: row.get(1)?,
            project: row.get(2)?,
            profile_id: row.get(9)?,
            goal: row.get(3)?,
            title: row.get(10)?,
            status: match status.as_str() {
                "running" => SessionStatus::Running,
                "waiting" => SessionStatus::Waiting,
                "stopped" => SessionStatus::Stopped,
                "completed" => SessionStatus::Completed,
                "failed" => SessionStatus::Failed,
                "unknown" => SessionStatus::Unknown,
                _ => SessionStatus::Failed,
            },
            created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
            updated_at: updated.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
        })
    }

    pub(super) fn switch_profile(
        &self,
        id: &str,
        agent: &str,
        profile: &str,
    ) -> Result<(), SessionError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction()
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let count = tx
            .execute(
                "UPDATE sessions SET profile_id=?1, agent=?2, updated_at=?3
             WHERE id=?4 AND parent_id IS NULL
               AND (status != 'running' OR NOT EXISTS (SELECT 1 FROM transcript WHERE session_id=?4))
               AND NOT EXISTS (SELECT 1 FROM card_sessions WHERE session_id=?4)",
                params![profile, agent, Utc::now().to_rfc3339(), id],
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if count != 1 {
            return Err(SessionError::Io(
                "Only an idle chat can switch profiles.".into(),
            ));
        }
        tx.execute("DELETE FROM session_instructions WHERE session_id=?1", [id])
            .map_err(|e| SessionError::Io(e.to_string()))?;
        tx.execute(
            "INSERT INTO operator_evidence_boundaries
             SELECT ?1, coalesce(max(id),0) FROM transcript WHERE session_id=?1
             ON CONFLICT(session_id) DO UPDATE SET after_message=excluded.after_message",
            [id],
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        tx.commit().map_err(|e| SessionError::Io(e.to_string()))
    }

    /// The last transcript row before the latest profile change, or 0.
    pub(super) fn profile_boundary(&self, id: &str) -> Result<i64, SessionError> {
        self.lock()?
            .query_row(
                "SELECT coalesce((SELECT after_message FROM operator_evidence_boundaries WHERE session_id=?1),0)",
                [id],
                |row| row.get(0),
            )
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    pub(super) fn operator_evidence(
        &self,
        project: &str,
        profile: &str,
        id: &str,
    ) -> Result<Vec<(i64, String)>, String> {
        use crate::user_model::error;
        let conn = self.lock().map_err(error)?;
        let matches: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions
             WHERE project=? AND profile_id=? AND id=? AND parent_id IS NULL
               AND NOT EXISTS(SELECT 1 FROM card_sessions WHERE session_id=sessions.id))",
                params![project, profile, id],
                |row| row.get(0),
            )
            .map_err(error)?;
        if !matches {
            return Err("Choose an operator session in this profile.".into());
        }
        let mut query = conn.prepare(
            "SELECT id,text FROM transcript
             WHERE session_id=?1 AND role IN ('user','queued','steer') AND rewind_id IS NULL
               AND id>coalesce((SELECT after_message FROM operator_evidence_boundaries WHERE session_id=?1),0)
             ORDER BY id DESC LIMIT 5",
        ).map_err(error)?;
        let mut rows = query
            .query_map([id], |row| {
                let text: String = row.get(1)?;
                Ok((
                    row.get(0)?,
                    crate::traces::TraceStore::redact(&text)
                        .chars()
                        .take(500)
                        .collect(),
                ))
            })
            .map_err(error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(error)?;
        rows.reverse();
        Ok(rows)
    }

    pub(super) fn create_session(
        &self,
        agent: &str,
        project: &str,
        goal: &str,
        profile: &str,
        kind: NewSession<'_>,
    ) -> Result<(Session, Option<i64>), SessionError> {
        let (parent, card) = kind.links();
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if let Some((parent, ..)) = parent {
            let status: String = tx
                .query_row(
                    "SELECT status FROM sessions WHERE id = ?1",
                    [parent],
                    |row| row.get(0),
                )
                .map_err(|e| SessionError::Io(e.to_string()))?;
            if status == "stopped" {
                return Err(SessionError::Stopped(parent.into()));
            }
            let running: i64 = tx
                .query_row(
                    "SELECT count(*) FROM sessions WHERE parent_id = ?1 AND status = 'running'",
                    [parent],
                    |row| row.get(0),
                )
                .map_err(|e| SessionError::Io(e.to_string()))?;
            if running >= crate::subagents::MAX_RUNNING {
                return Err(SessionError::Io(format!(
                    "at most {} subagents can run per parent",
                    crate::subagents::MAX_RUNNING
                )));
            }
        }
        let now = Utc::now();
        let session = Session {
            id: kind.new_id(),
            parent_id: parent.map(|(id, ..)| id.to_string()),
            card_id: card.map(str::to_string),
            agent: agent.to_string(),
            project: project.to_string(),
            profile_id: profile.into(),
            goal: goal.to_string(),
            title: None,
            status: SessionStatus::Running,
            created_at: now,
            updated_at: now,
        };
        tx.execute(
            "INSERT INTO sessions (id, agent, project, goal, status, created_at, updated_at, parent_id, profile_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                session.id,
                session.agent,
                session.project,
                session.goal,
                "running",
                now.to_rfc3339(),
                now.to_rfc3339(),
                session.parent_id,
                session.profile_id,
            ],
        )
        .map_err(|e| SessionError::Io(format!("create: {e}")))?;
        if let Some(card) = card {
            tx.execute(
                "INSERT INTO card_sessions (card_id, session_id, created_at) VALUES (?1, ?2, ?3)",
                params![card, session.id, now.to_rfc3339()],
            )
            .map_err(|e| SessionError::Io(format!("link child to card: {e}")))?;
        }
        let index = parent.map(|(id, call_id, description)| {
            let text = serde_json::json!({
                "id":call_id, "session_id":session.id, "agent":agent, "description":description,
                "status":"running", "result_excerpt":"",
            }).to_string();
            tx.execute(
                "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, 'subagent', ?3)",
                params![id, now.to_rfc3339(), text],
            ).map(|_| tx.last_insert_rowid()).map_err(|e| SessionError::Io(e.to_string()))
        }).transpose()?;
        tx.commit().map_err(|e| SessionError::Io(e.to_string()))?;
        Ok((session, index))
    }

    /// Set the title only while it is still absent; never overwrite.
    pub(super) fn set_title(&self, id: &str, title: &str) -> Result<(), SessionError> {
        let changed = self
            .lock()?
            .execute(
                "UPDATE sessions SET title = ?1 WHERE id = ?2 AND title IS NULL",
                params![title, id],
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if changed == 0 {
            return Err(SessionError::Io(
                "Session not found or already titled.".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn get(&self, id: &str) -> Result<Option<Session>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT s.id, s.agent, s.project, s.goal, s.status, s.created_at, s.updated_at,
                        s.parent_id, c.card_id, s.profile_id, s.title
                 FROM sessions s LEFT JOIN card_sessions c ON c.session_id = s.id WHERE s.id = ?1",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let found = stmt
            .query_row(params![id], Self::parse_session)
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))?;
        Ok(found)
    }

    pub(super) fn chat_draft(
        &self,
        id: &str,
        project: &str,
    ) -> Result<Option<String>, SessionError> {
        self.lock()?
            .query_row(
                "SELECT chat_draft FROM sessions WHERE id=?1 AND project=?2 AND parent_id IS NULL
                 AND NOT EXISTS (SELECT 1 FROM card_sessions WHERE session_id=?1)",
                params![id, project],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))?
            .ok_or_else(|| SessionError::NotFound(id.into()))
    }

    pub(super) fn set_chat_draft(
        &self,
        id: &str,
        project: &str,
        text: Option<&str>,
        expected: Option<Option<&str>>,
    ) -> Result<bool, SessionError> {
        let (expected, unconditional) = match expected {
            None => (None, true),
            Some(inner) => (inner, false),
        };
        self.lock()?
            .query_row(
                "UPDATE sessions
                 SET chat_draft=CASE WHEN ?5 THEN ?3
                                     WHEN chat_draft IS NULL THEN ?3
                                     WHEN ?4 IS NOT NULL AND chat_draft=?4 THEN ?3
                                     ELSE chat_draft END
                 WHERE id=?1 AND project=?2 AND parent_id IS NULL
                 AND NOT EXISTS (SELECT 1 FROM card_sessions WHERE session_id=?1)
                 RETURNING chat_draft IS ?3",
                params![id, project, text, expected, unconditional],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))?
            .ok_or_else(|| SessionError::NotFound(id.into()))
    }

    pub(super) fn list(&self, project: Option<&str>) -> Result<Vec<Session>, SessionError> {
        let conn = self.lock()?;
        // The project filter runs in SQLite on the sessions_project index, so a
        // filtered listing reads one project's rows instead of the whole table.
        let sql = match project {
            Some(_) => {
                "SELECT s.id, s.agent, s.project, s.goal, s.status, s.created_at, s.updated_at,
                        s.parent_id, c.card_id, s.profile_id, s.title
                 FROM sessions s LEFT JOIN card_sessions c ON c.session_id = s.id
                 WHERE s.project = ?1"
            }
            None => {
                "SELECT s.id, s.agent, s.project, s.goal, s.status, s.created_at, s.updated_at,
                     s.parent_id, c.card_id, s.profile_id, s.title
              FROM sessions s LEFT JOIN card_sessions c ON c.session_id = s.id"
            }
        };
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = match project {
            Some(p) => stmt.query_map(params![p], Self::parse_session),
            None => stmt.query_map([], Self::parse_session),
        }
        .map_err(|e| SessionError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    /// One grouped read of session activity for every project: the count of
    /// running or waiting sessions and the newest `updated_at`. Callers that
    /// summarise all projects use this instead of listing each project.
    pub(super) fn project_activity(&self) -> Result<Vec<ProjectActivity>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT project, SUM(status IN ('running','waiting')), MAX(updated_at)
                 FROM sessions GROUP BY project",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                let updated: Option<String> = row.get(2)?;
                let last_activity = match updated {
                    Some(text) => {
                        let parsed: DateTime<Utc> =
                            text.parse().map_err(|_| rusqlite::Error::InvalidQuery)?;
                        Some(parsed)
                    }
                    None => None,
                };
                Ok(ProjectActivity {
                    project: row.get(0)?,
                    active: row.get::<_, i64>(1)? as usize,
                    last_activity,
                })
            })
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let mut out = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))?;
        out.sort_by(|a, b| a.project.cmp(&b.project));
        Ok(out)
    }

    pub(super) fn set_status(&self, id: &str, status: SessionStatus) -> Result<(), SessionError> {
        if status == SessionStatus::Stopped {
            return self.stop_with_injection(id, None, None);
        }
        let conn = self.lock()?;
        let label = match status {
            SessionStatus::Running => "running",
            SessionStatus::Waiting => "waiting",
            SessionStatus::Stopped => "stopped",
            SessionStatus::Completed => "completed",
            SessionStatus::Failed => "failed",
            SessionStatus::Unknown => "unknown",
        };
        let changed = conn
            .execute(
                "UPDATE sessions SET status = ?1, updated_at = ?2 WHERE id = ?3 AND status != 'stopped'",
                params![label, Utc::now().to_rfc3339(), id],
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if changed == 0
            && !conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
                    [id],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(|e| SessionError::Io(e.to_string()))?
        {
            return Err(SessionError::NotFound(id.to_string()));
        }
        Ok(())
    }

    pub(super) fn fail_running(&self, id: &str) -> Result<(), SessionError> {
        self.lock()?.execute(
            "UPDATE sessions SET status = 'failed', updated_at = ?2 WHERE id = ?1 AND status = 'running'",
            params![id, Utc::now().to_rfc3339()],
        ).map_err(|e| SessionError::Io(e.to_string()))?;
        Ok(())
    }

    pub(super) fn resume_stopped(&self, id: &str) -> Result<(), SessionError> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "UPDATE sessions SET status = 'running', updated_at = ?2
             WHERE id = ?1 AND status = 'stopped' AND parent_id IS NULL
               AND NOT EXISTS (SELECT 1 FROM card_sessions WHERE session_id = ?1)",
                params![id, Utc::now().to_rfc3339()],
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if changed != 0 {
            self.cancel_tokens().remove(id);
        }
        Ok(())
    }

    pub(super) fn stop_with_injection(
        &self,
        id: &str,
        project: Option<&str>,
        injection: Option<&Injection>,
    ) -> Result<(), SessionError> {
        let now = Utc::now().to_rfc3339();
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(Self::injection_error)?;
        let changed = tx
            .prepare(
                "WITH RECURSIVE family(id) AS (
                 SELECT id FROM sessions WHERE id = ?1 AND (?2 IS NULL OR project = ?2)
                 UNION ALL
                 SELECT s.id FROM sessions s JOIN family f ON s.parent_id = f.id
             )
             UPDATE sessions SET status = 'stopped', updated_at = ?3
             WHERE id IN (SELECT id FROM family)
               AND (id = ?1 OR status IN ('running', 'waiting'))
             RETURNING id",
            )
            .and_then(|mut stmt| {
                stmt.query_map(params![id, project, now], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|e| SessionError::Io(e.to_string()))?;
        if changed.is_empty() {
            return Err(SessionError::NotFound(id.to_string()));
        }
        if let Some(injection) = injection {
            tx.execute(
                "UPDATE injections SET state='delivered', delivered_at=?2 WHERE id=?1",
                params![injection.id, now],
            )
            .map_err(Self::injection_error)?;
        }
        for id in &changed {
            tx.execute(
                "UPDATE injections SET state='rejected' WHERE session_id=?1 AND state='pending'",
                [id],
            )
            .map_err(Self::injection_error)?;
        }
        tx.commit().map_err(Self::injection_error)?;
        {
            let cancels = self.cancel_tokens();
            for id in changed {
                if let Some(token) = cancels.get(&id).and_then(Weak::upgrade) {
                    token.stopped.store(true, Ordering::Release);
                }
            }
        }
        Ok(())
    }

    pub(super) fn cancellation(&self, id: &str) -> Arc<SessionSignals> {
        // Match stop's lock order to avoid losing a Stop between the durable
        // state read and token registration.
        self.lock()
            .ok()
            .and_then(|conn| {
                let mut cancels = self.cancel_tokens();
                cancels.retain(|_, token| token.strong_count() > 0);
                if let Some(token) = cancels.get(id).and_then(Weak::upgrade) {
                    return Some(token);
                }
                let stopped = conn
                    .query_row(
                        "SELECT status = 'stopped' FROM sessions WHERE id = ?1",
                        [id],
                        |row| row.get(0),
                    )
                    .unwrap_or(true);
                let token = Arc::new(SessionSignals {
                    stopped: AtomicBool::new(stopped),
                    steering: AtomicBool::new(Self::has_steer(&conn, id)),
                    generation: AtomicU64::new(0),
                });
                cancels.insert(id.to_string(), Arc::downgrade(&token));
                Some(token)
            })
            .unwrap_or_else(|| {
                Arc::new(SessionSignals {
                    stopped: AtomicBool::new(true),
                    ..SessionSignals::default()
                })
            })
    }

    pub(super) fn append(&self, id: &str, role: &str, text: &str) -> Result<(), SessionError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(Self::injection_error)?;
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, ?3, ?4)",
            params![id, now, role, text],
        )
        .map_err(|e| SessionError::Io(format!("append: {e}")))?;
        tx.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now, id],
        )
        .map_err(|e| SessionError::Io(e.to_string()))?;
        tx.commit().map_err(Self::injection_error)
    }

    pub(super) fn record_verification(
        &self,
        id: &str,
        payload: &serde_json::Value,
    ) -> Result<(), SessionError> {
        self.lock()?
            .execute(
                "INSERT INTO session_verifications VALUES (?1, ?2)
             ON CONFLICT(session_id) DO UPDATE SET payload=excluded.payload",
                params![id, payload.to_string()],
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        Ok(())
    }

    pub(super) fn verification(&self, id: &str) -> Result<Option<serde_json::Value>, SessionError> {
        let raw: Option<String> = self
            .lock()?
            .query_row(
                "SELECT payload FROM session_verifications WHERE session_id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))?;
        raw.map(|value| serde_json::from_str(&value).map_err(|e| SessionError::Io(e.to_string())))
            .transpose()
    }

    pub(super) fn finish_subagent(
        &self,
        parent: &str,
        index: i64,
        text: &str,
        child: &Session,
        thinking: &str,
        instructions: Option<&crate::instructions::Instructions>,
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
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(Self::injection_error)?;
        let now = Utc::now().to_rfc3339();
        let changed = tx.execute(
            "UPDATE transcript SET text = ?1 WHERE session_id = ?2 AND id = ?3 AND role = 'subagent'",
            params![text, parent, index],
        ).map_err(|e| SessionError::Io(e.to_string()))?;
        if changed == 0 {
            return Err(SessionError::Io(
                "subagent transcript entry is missing".into(),
            ));
        }
        tx.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now, parent],
        )
        .map_err(Self::injection_error)?;
        if label.is_some() || !thinking.is_empty() {
            tx.execute(
                "UPDATE sessions SET updated_at=?2,
                    status=CASE WHEN ?3 IS NOT NULL AND status='running' THEN ?3 ELSE status END
                 WHERE id=?1",
                params![child.id, now, label],
            )
            .map_err(Self::injection_error)?;
        }
        if !thinking.is_empty() {
            tx.execute(
                "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, 'thinking', ?3)",
                params![child.id, now, thinking],
            )
            .map_err(Self::injection_error)?;
        }
        if let Some(instructions) = instructions {
            Self::write_instructions(&tx, &child.id, instructions).map_err(SessionError::Io)?;
        }
        tx.commit().map_err(Self::injection_error)
    }

    pub(super) fn instructions(
        &self,
        id: &str,
    ) -> Result<Option<crate::instructions::Instructions>, String> {
        let conn = self.lock().map_err(|error| error.to_string())?;
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload FROM session_instructions WHERE session_id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| error.to_string())?;
        payload
            .map(|text| serde_json::from_str(&text))
            .transpose()
            .map_err(|error| error.to_string())
    }

    pub(super) fn save_instructions(
        &self,
        id: &str,
        instructions: &crate::instructions::Instructions,
    ) -> Result<(), String> {
        let conn = self.lock().map_err(|error| error.to_string())?;
        Self::write_instructions(&conn, id, instructions)
    }

    pub(super) fn write_instructions(
        conn: &Connection,
        id: &str,
        instructions: &crate::instructions::Instructions,
    ) -> Result<(), String> {
        let payload = serde_json::to_string(instructions).map_err(|error| error.to_string())?;
        conn.execute(
            "INSERT INTO session_instructions (session_id, payload) VALUES (?1, ?2)
             ON CONFLICT (session_id) DO UPDATE SET payload = excluded.payload",
            params![id, payload],
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub(super) fn append_chat_user(
        &self,
        id: &str,
        text: &str,
        ids: &[&str],
        consume_draft: bool,
    ) -> Result<i64, SessionError> {
        let mut conn = self.lock()?;
        (|| -> rusqlite::Result<i64> {
            let tx = conn.transaction()?;
            let at = Utc::now().to_rfc3339();
            tx.execute(
                "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, 'user', ?3)",
                params![id, at, text],
            )?;
            let index = tx.last_insert_rowid();
            if !ids.is_empty() {
                let refs = serde_json::json!({"ids": ids}).to_string();
                tx.execute("INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, 'attachments', ?3)", params![id, at, refs])?;
            }
            tx.execute("DELETE FROM session_rewinds WHERE session_id=?1", [id])?;
            tx.execute("UPDATE sessions SET updated_at = ?1 WHERE id = ?2", params![at, id])?;
            if consume_draft {
                tx.execute(
                    "UPDATE sessions SET chat_draft=NULL WHERE id=?1 AND chat_draft=?2",
                    params![id, text],
                )?;
            }
            tx.commit()?;
            Ok(index)
        })().map_err(|err| SessionError::Io(format!("append: {err}")))
    }

    pub(super) fn rewind(
        &self,
        session: &str,
    ) -> Result<Option<(String, Option<i64>, String)>, SessionError> {
        self.lock()?
            .query_row(
                "SELECT id, boundary, plan FROM session_rewinds WHERE session_id=?1",
                [session],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    pub(super) fn mark_reverted(
        &self,
        session: &str,
        id: &str,
        boundary: Option<i64>,
        plan: &str,
    ) -> Result<(), SessionError> {
        let mut conn = self.lock()?;
        (|| -> rusqlite::Result<()> {
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE transcript SET rewind_id=?2 WHERE session_id=?1 AND id>=?3 AND rewind_id IS NULL",
                params![session, id, boundary],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO session_rewinds (session_id,id,boundary,plan) VALUES (?1,?2,?3,?4)",
                params![session, id, boundary, plan],
            )?;
            tx.execute("UPDATE sessions SET updated_at=?2 WHERE id=?1", params![session, Utc::now().to_rfc3339()])?;
            tx.commit()
        })().map_err(|e| SessionError::Io(e.to_string()))
    }

    pub(super) fn mark_redone(&self, session: &str, id: &str) -> Result<(), SessionError> {
        let mut conn = self.lock()?;
        (|| -> rusqlite::Result<()> {
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE transcript SET rewind_id=NULL WHERE session_id=?1 AND rewind_id=?2",
                params![session, id],
            )?;
            tx.execute(
                "DELETE FROM session_rewinds WHERE session_id=?1 AND id=?2",
                params![session, id],
            )?;
            tx.execute(
                "UPDATE sessions SET updated_at=?2 WHERE id=?1",
                params![session, Utc::now().to_rfc3339()],
            )?;
            tx.commit()
        })()
        .map_err(|e| SessionError::Io(e.to_string()))
    }

    pub(super) fn link_card(&self, card_id: &str, session_id: &str) -> Result<(), SessionError> {
        self.lock()?
            .execute(
                "INSERT OR IGNORE INTO card_sessions (card_id, session_id, created_at)
                 VALUES (?1, ?2, ?3)",
                params![card_id, session_id, Utc::now().to_rfc3339()],
            )
            .map_err(|e| SessionError::Io(format!("link card: {e}")))?;
        Ok(())
    }

    pub(super) fn card_for_session(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, SessionError> {
        self.lock()?
            .query_row(
                "SELECT card_id FROM card_sessions WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    pub(super) fn card_sessions(&self, card_id: &str) -> Result<Vec<String>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT c.session_id FROM card_sessions c JOIN sessions s ON s.id = c.session_id
                 WHERE c.card_id = ?1 AND s.parent_id IS NULL
                 ORDER BY c.created_at DESC, c.rowid DESC",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![card_id], |row| row.get(0))
            .map_err(|e| SessionError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<String>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    pub(super) fn put_child_card(
        &self,
        parent: &str,
        child: &crate::board::Card,
        text: &str,
    ) -> Result<(), SessionError> {
        let err = |e: rusqlite::Error| SessionError::Io(e.to_string());
        let conn = self.lock()?;
        let tx = conn.unchecked_transaction().map_err(err)?;
        let existing: Option<i64> = tx
            .query_row(
                "SELECT transcript_id FROM child_card_entries WHERE card_id = ?1",
                [&child.id],
                |row| row.get(0),
            )
            .optional()
            .map_err(err)?;
        if let Some(id) = existing {
            tx.execute(
                "UPDATE transcript SET text = ?1 WHERE id = ?2 AND text != ?1",
                params![text, id],
            )
            .map_err(err)?;
        } else {
            let created = child.created_at.to_rfc3339();
            let session: Option<String> = tx.query_row(
                "SELECT c.session_id FROM card_sessions c JOIN sessions s ON s.id = c.session_id
                 WHERE c.card_id = ?1 AND s.project = ?2 AND s.parent_id IS NULL
                 ORDER BY CASE WHEN julianday(c.created_at) <= julianday(?3) THEN 0 ELSE 1 END,
                   CASE WHEN julianday(c.created_at) <= julianday(?3) THEN c.rowid END DESC,
                   c.rowid LIMIT 1",
                 params![parent, child.project_id, created],
                 |row| row.get(0),
            ).optional().map_err(err)?;
            if let Some(session) = session {
                tx.execute(
                    "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, 'child_card', ?3)",
                    params![session, created, text],
                ).map_err(err)?;
                let transcript_id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO child_card_entries (card_id, transcript_id) VALUES (?1, ?2)",
                    params![child.id, transcript_id],
                )
                .map_err(err)?;
            }
        }
        tx.execute(
            "UPDATE transcript SET text=?2 WHERE id IN
                (SELECT transcript_id FROM delegation_chat_entries WHERE card_id=?1)
             AND text != ?2",
            params![child.id, text],
        )
        .map_err(err)?;
        tx.commit().map_err(err)
    }

    pub(super) fn link_delegation_chat(
        &self,
        parent: &str,
        session: &str,
        children: &[serde_json::Value],
    ) -> Result<(), SessionError> {
        let err = |e: rusqlite::Error| SessionError::Io(e.to_string());
        let conn = self.lock()?;
        let tx = conn.unchecked_transaction().map_err(err)?;
        for child in children {
            let id = child["card_id"]
                .as_str()
                .ok_or_else(|| SessionError::Io("missing child card id".into()))?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM delegation_chat_entries WHERE session_id=?1 AND card_id=?2)",
                params![session, id], |row| row.get(0),
            ).map_err(err)?;
            if !exists {
                let value = crate::delegation::transcript_entry(child);
                tx.execute(
                    "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, 'child_card', ?3)",
                    params![session, chrono::Utc::now().to_rfc3339(), value.to_string()],
                ).map_err(err)?;
                tx.execute(
                    "INSERT INTO delegation_chat_entries VALUES (?1,?2,?3,?4)",
                    params![parent, session, id, tx.last_insert_rowid()],
                )
                .map_err(err)?;
            }
        }
        tx.commit().map_err(err)
    }

    pub(super) fn last_assistant(&self, id: &str) -> Result<Option<String>, SessionError> {
        self.lock()?
            .query_row(
                "SELECT text FROM transcript WHERE session_id = ?1 AND role = 'assistant'
             AND rewind_id IS NULL ORDER BY id DESC LIMIT 1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| SessionError::Io(err.to_string()))
    }

    pub(super) fn delegation_parents(&self, id: &str) -> Result<Vec<String>, SessionError> {
        let conn = self.lock()?;
        let err = |e: rusqlite::Error| SessionError::Io(e.to_string());
        let mut stmt = conn
            .prepare("SELECT DISTINCT parent_id FROM delegation_chat_entries WHERE session_id=?1")
            .map_err(err)?;
        let rows = stmt
            .query_map([id], |row| row.get::<_, String>(0))
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }

    pub(super) fn notices(&self, id: &str) -> Result<Vec<(DateTime<Utc>, String)>, SessionError> {
        let err = |e: rusqlite::Error| SessionError::Io(e.to_string());
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT at, text FROM transcript
                 WHERE session_id = ?1 AND role = 'harness_notice' AND rewind_id IS NULL ORDER BY id",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([id], |row| {
                let at: String = row.get(0)?;
                Ok((
                    at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    row.get(1)?,
                ))
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub(super) fn card_compactions(
        &self,
        project: &str,
    ) -> Result<BTreeMap<String, CardCompactions>, SessionError> {
        let err = |e: rusqlite::Error| SessionError::Io(e.to_string());
        let conn = self.lock()?;
        let mut stmt = conn.prepare(CARD_COMPACTIONS).map_err(err)?;
        let rows = stmt
            .query_map([project], |row| {
                let started: String = row.get(2)?;
                Ok((
                    row.get::<_, String>(0)?,
                    RunCompactions {
                        session_id: row.get(1)?,
                        started_at: started.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                        count: row.get::<_, i64>(3)?.max(0) as u64,
                    },
                ))
            })
            .map_err(err)?;
        let mut out = BTreeMap::<String, CardCompactions>::new();
        for row in rows {
            let (card, run) = row.map_err(err)?;
            let entry = out.entry(card).or_default();
            entry.total += run.count;
            entry.runs.push(run);
        }
        Ok(out)
    }

    pub(super) fn recorded_transcript(
        &self,
        id: &str,
    ) -> Result<Vec<TranscriptEntry>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT t.at, t.role, t.text, t.id, t.rewind_id IS NOT NULL,
                coalesce(t.rewind_id = r.id, 0)
                FROM transcript t LEFT JOIN session_rewinds r ON r.session_id=t.session_id
                WHERE t.session_id = ?1 ORDER BY t.id",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![id], |row| {
                let at: String = row.get(0)?;
                Ok(TranscriptEntry {
                    at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    role: row.get(1)?,
                    text: row.get(2)?,
                    index: row.get(3)?,
                    reverted: row.get(4)?,
                    redoable: row.get(5)?,
                })
            })
            .map_err(|e| SessionError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn recent_shell_commands(
        &self,
        id: &str,
        terminal: &str,
    ) -> Result<Vec<String>, SessionError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT substr(json_extract(text, '$.arguments.command'), 1, 240),
                    json_type(text, '$.arguments.secret_env') IS NOT NULL
             FROM transcript
             WHERE session_id=?1 AND role='tool' AND rewind_id IS NULL
               AND CASE WHEN json_valid(text) THEN json_extract(text, '$.name')='managed_shell'
                    AND coalesce(json_extract(text, '$.arguments.terminal'), 'default')=?2
                    AND json_type(text, '$.arguments.command')='text' ELSE 0 END
             ORDER BY id DESC LIMIT 8",
            )
            .map_err(|err| SessionError::Io(err.to_string()))?;
        let commands = stmt
            .query_map(params![id, terminal], |row| {
                let hidden: bool = row.get(1)?;
                let text: String = row.get(0)?;
                Ok(if hidden {
                    "[REDACTED command]".into()
                } else {
                    crate::terminal::redact(&text, &[])
                })
            })
            .map_err(|err| SessionError::Io(err.to_string()))?;
        let mut commands = commands
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| SessionError::Io(err.to_string()))?;
        commands.reverse();
        Ok(commands)
    }

    pub(super) fn inject(
        &self,
        session_id: &str,
        kind: InjectionKind,
        text: &str,
    ) -> Result<Injection, SessionError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(Self::injection_error)?;
        let status: String = tx
            .query_row(
                "SELECT status FROM sessions WHERE id = ?1",
                params![session_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| SessionError::Io(e.to_string()))?
            .ok_or_else(|| SessionError::NotFound(session_id.to_string()))?;
        if kind != InjectionKind::Stop && !matches!(status.as_str(), "running" | "waiting") {
            return Err(SessionError::Io("the session is not active".into()));
        }
        let injection = Injection {
            id: format!("inj-{}", Uuid::new_v4()),
            session_id: session_id.to_string(),
            kind,
            text: text.to_string(),
            source: None,
            state: InjectionState::Pending,
            created_at: Utc::now(),
            delivered_at: None,
            message_index: None,
        };
        tx.execute(
            "INSERT INTO injections (id, session_id, kind, text, state, created_at, position)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6,
                (SELECT coalesce(max(coalesce(position, rowid)), 0) + 1 FROM injections WHERE session_id=?2))",
            params![
                injection.id,
                injection.session_id,
                match injection.kind {
                    InjectionKind::Steer => "steer",
                    InjectionKind::Queue => "queue",
                    InjectionKind::Stop => "stop",
                },
                injection.text,
                "pending",
                injection.created_at.to_rfc3339()
            ],
        )
        .map_err(|e| SessionError::Io(format!("inject: {e}")))?;
        let steer_targets = if kind == InjectionKind::Steer {
            let mut stmt = tx
                .prepare(
                    "WITH RECURSIVE family(id) AS (
                         SELECT id FROM sessions WHERE id = ?1
                         UNION ALL
                         SELECT s.id FROM sessions s JOIN family f ON s.parent_id = f.id
                     )
                     SELECT id FROM sessions
                     WHERE id IN (SELECT id FROM family)
                       AND (id = ?1 OR status IN ('running', 'waiting'))",
                )
                .map_err(|e| SessionError::Io(e.to_string()))?;
            stmt.query_map(params![session_id], |row| row.get::<_, String>(0))
                .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
                .map_err(|e| SessionError::Io(e.to_string()))?
        } else {
            Vec::new()
        };
        tx.commit().map_err(Self::injection_error)?;
        if kind == InjectionKind::Steer {
            let cancels = self.cancel_tokens();
            for id in steer_targets {
                if let Some(token) = cancels.get(&id).and_then(Weak::upgrade) {
                    token.steering.store(true, Ordering::Release);
                    token.generation.fetch_add(1, Ordering::Release);
                }
            }
        }
        Ok(injection)
    }

    pub(super) fn queue_forge_event(
        &self,
        card: &str,
        event: &str,
        running: bool,
        text: &str,
    ) -> Result<bool, SessionError> {
        let id = format!("forge-{event}");
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(Self::injection_error)?;
        let existing: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM injections WHERE id=?1)",
                [&id],
                |r| r.get(0),
            )
            .map_err(Self::injection_error)?;
        if existing || !running {
            return Ok(existing);
        }
        let added = tx.execute(
            "INSERT INTO injections (id,session_id,kind,text,state,created_at,position)
             SELECT ?1,s.id,'queue',?2,'pending',?3,
               (SELECT coalesce(max(coalesce(position,rowid)),0)+1 FROM injections WHERE session_id=s.id)
             FROM card_sessions c JOIN sessions s ON s.id=c.session_id
             WHERE c.card_id=?4 AND s.parent_id IS NULL AND s.status IN ('running','waiting')
             ORDER BY c.created_at DESC,c.rowid DESC LIMIT 1",
            params![id, text, Utc::now().to_rfc3339(), card],
        ).map_err(Self::injection_error)?;
        tx.commit().map_err(Self::injection_error)?;
        Ok(added > 0)
    }

    pub(super) fn injections(&self, session_id: &str) -> Result<Vec<Injection>, SessionError> {
        let conn = self.lock()?;
        Self::read_injections(&conn, session_id)
    }

    pub(super) fn read_injections(
        conn: &Connection,
        session_id: &str,
    ) -> Result<Vec<Injection>, SessionError> {
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, kind, text, state, created_at, delivered_at
                 FROM injections WHERE session_id = ?1 ORDER BY coalesce(position, rowid), rowid",
            )
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![session_id], |row| {
                let id: String = row.get(0)?;
                let kind: String = row.get(2)?;
                let state: String = row.get(4)?;
                let created: String = row.get(5)?;
                let delivered: Option<String> = row.get(6)?;
                Ok(Injection {
                    source: id.starts_with("forge-").then(|| "forge_event".into()),
                    id,
                    session_id: row.get(1)?,
                    kind: match kind.as_str() {
                        "steer" => InjectionKind::Steer,
                        "queue" => InjectionKind::Queue,
                        _ => InjectionKind::Stop,
                    },
                    text: row.get(3)?,
                    state: match state.as_str() {
                        "delivered" => InjectionState::Delivered,
                        "rejected" => InjectionState::Rejected,
                        _ => InjectionState::Pending,
                    },
                    created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    delivered_at: delivered
                        .map(|v| v.parse().map_err(|_| rusqlite::Error::InvalidQuery))
                        .transpose()?,
                    message_index: None,
                })
            })
            .map_err(|e| SessionError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))
    }

    pub(super) fn injection_error(error: rusqlite::Error) -> SessionError {
        SessionError::Io(error.to_string())
    }

    pub(super) fn has_steer(conn: &Connection, id: &str) -> bool {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM injections WHERE session_id=?1 AND kind='steer' AND state='pending')",
            [id],
            |row| row.get(0),
        )
        .unwrap_or(false)
    }

    pub(super) fn signal_steer(&self, id: &str, value: bool) {
        let cancels = self.cancel_tokens();
        if let Some(token) = cancels.get(id).and_then(Weak::upgrade) {
            token.steering.store(value, Ordering::Release);
        }
    }

    pub(super) fn update_queue(
        &self,
        session_id: &str,
        id: &str,
        text: Option<&str>,
        before: Option<Option<&str>>,
        cancel: bool,
    ) -> Result<(), SessionError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(Self::injection_error)?;
        let mut queue: Vec<_> = Self::read_injections(&tx, session_id)?
            .into_iter()
            .filter(|i| i.kind == InjectionKind::Queue && i.state == InjectionState::Pending)
            .map(|i| i.id)
            .collect();
        let from = queue
            .iter()
            .position(|item| item == id)
            .ok_or_else(|| SessionError::Io("the queued message is not pending".into()))?;
        if cancel {
            tx.execute("UPDATE injections SET state='rejected' WHERE id=?1", [id])
                .map_err(Self::injection_error)?;
        }
        if let Some(text) = text {
            if id.starts_with("forge-") {
                return Err(SessionError::Io("Forge event text cannot be edited".into()));
            }
            tx.execute(
                "UPDATE injections SET text=?2 WHERE id=?1",
                params![id, text],
            )
            .map_err(Self::injection_error)?;
        }
        if let Some(before) = before {
            if before != Some(id) {
                let entry = queue.remove(from);
                let to = before
                    .map(|key| {
                        queue.iter().position(|item| item == key).ok_or_else(|| {
                            SessionError::Io("the destination is not pending".into())
                        })
                    })
                    .transpose()?
                    .unwrap_or(queue.len());
                queue.insert(to, entry);
                let base: i64 = tx.query_row(
                    "SELECT coalesce(max(coalesce(position, rowid)), 0) FROM injections WHERE session_id=?1",
                    [session_id],
                    |row| row.get(0),
                ).map_err(Self::injection_error)?;
                for (index, id) in queue.iter().enumerate() {
                    tx.execute(
                        "UPDATE injections SET position=?2 WHERE id=?1",
                        params![id, base + index as i64 + 1],
                    )
                    .map_err(Self::injection_error)?;
                }
            }
        }
        tx.commit().map_err(Self::injection_error)
    }

    pub(super) fn deliver_injection(
        &self,
        session_id: &str,
        kind: Option<InjectionKind>,
        transcript: bool,
        close_if_empty: bool,
        held: &[String],
    ) -> Result<Option<Injection>, SessionError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(Self::injection_error)?;
        let Some(injection) = Self::read_injections(&tx, session_id)?
            .into_iter()
            .filter(|i| {
                i.state == InjectionState::Pending
                    && kind.is_none_or(|kind| kind == i.kind)
                    && !held.contains(&i.id)
            })
            .min_by_key(|i| {
                if transcript {
                    match i.kind {
                        InjectionKind::Stop => 0,
                        InjectionKind::Steer => 1,
                        InjectionKind::Queue => 2,
                    }
                } else {
                    0
                }
            })
        else {
            if close_if_empty {
                // Close the acceptance window atomically with finding the queue empty.
                tx.execute(
                    "UPDATE sessions SET status='completed', updated_at=?2 WHERE id=?1 AND status='running'",
                    params![session_id, Utc::now().to_rfc3339()],
                ).map_err(Self::injection_error)?;
                tx.commit().map_err(Self::injection_error)?;
            }
            return Ok(None);
        };
        let at = Utc::now();
        tx.execute(
            "UPDATE injections SET state = 'delivered', delivered_at = ?1 WHERE id = ?2",
            params![at.to_rfc3339(), injection.id],
        )
        .map_err(Self::injection_error)?;
        let message_index = if transcript && injection.kind != InjectionKind::Stop {
            tx.execute(
                "INSERT INTO transcript (session_id, at, role, text) VALUES (?1, ?2, ?3, ?4)",
                params![
                    session_id,
                    at.to_rfc3339(),
                    if injection.source.is_some() {
                        "forge_event"
                    } else if injection.kind == InjectionKind::Steer {
                        "steer"
                    } else {
                        "queued"
                    },
                    injection.text
                ],
            )
            .map_err(Self::injection_error)?;
            let index = tx.last_insert_rowid();
            tx.execute(
                "DELETE FROM session_rewinds WHERE session_id=?1",
                [session_id],
            )
            .map_err(Self::injection_error)?;
            Some(index)
        } else {
            None
        };
        tx.commit().map_err(Self::injection_error)?;
        if injection.kind == InjectionKind::Steer {
            self.signal_steer(session_id, Self::has_steer(&conn, session_id));
        }
        Ok(Some(Injection {
            state: InjectionState::Delivered,
            delivered_at: Some(at),
            message_index,
            ..injection
        }))
    }

    pub(super) fn search_page(
        &self,
        project: &str,
        needle: &str,
        page: Option<SessionSearchPage>,
    ) -> Result<Vec<Session>, SessionError> {
        // Wildcard semantics: `%` any run, `_` one character; ties break on id
        // so the cursor order is total and pages never skip or repeat.
        let conn = self.lock()?;
        let pattern = format!("%{needle}%");
        let (sql, limit) = match &page {
            None => (
                "SELECT DISTINCT s.id, s.agent, s.project, s.goal, s.status, s.created_at, s.updated_at,
                                 s.parent_id, c.card_id, s.profile_id, s.title
                 FROM sessions s LEFT JOIN transcript t ON t.session_id = s.id
                 LEFT JOIN card_sessions c ON c.session_id = s.id
                 WHERE s.project = ?1 AND (s.title LIKE ?2 OR s.goal LIKE ?2 OR t.text LIKE ?2)
                 ORDER BY s.updated_at DESC, s.id DESC",
                None,
            ),
            Some(SessionSearchPage {
                limit,
                before: Some(_),
            }) => (
                "SELECT DISTINCT s.id, s.agent, s.project, s.goal, s.status, s.created_at, s.updated_at,
                                 s.parent_id, c.card_id, s.profile_id, s.title
                 FROM sessions s LEFT JOIN transcript t ON t.session_id = s.id
                 LEFT JOIN card_sessions c ON c.session_id = s.id
                 WHERE s.project = ?1 AND (s.title LIKE ?2 OR s.goal LIKE ?2 OR t.text LIKE ?2)
                   AND (s.updated_at < ?3 OR (s.updated_at = ?3 AND s.id < ?4))
                 ORDER BY s.updated_at DESC, s.id DESC LIMIT ?5",
                Some(*limit),
            ),
            Some(SessionSearchPage { limit, before: None }) => (
                "SELECT DISTINCT s.id, s.agent, s.project, s.goal, s.status, s.created_at, s.updated_at,
                                 s.parent_id, c.card_id, s.profile_id, s.title
                 FROM sessions s LEFT JOIN transcript t ON t.session_id = s.id
                 LEFT JOIN card_sessions c ON c.session_id = s.id
                 WHERE s.project = ?1 AND (s.title LIKE ?2 OR s.goal LIKE ?2 OR t.text LIKE ?2)
                 ORDER BY s.updated_at DESC, s.id DESC LIMIT ?3",
                Some(*limit),
            ),
        };
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| SessionError::Io(e.to_string()))?;
        let rows = match (&page, limit) {
            (
                Some(SessionSearchPage {
                    before: Some(cursor),
                    ..
                }),
                Some(limit),
            ) => stmt.query_map(
                params![
                    project,
                    pattern,
                    cursor.at.to_rfc3339(),
                    cursor.id,
                    limit as i64
                ],
                Self::parse_session,
            ),
            (_, Some(limit)) => {
                stmt.query_map(params![project, pattern, limit as i64], Self::parse_session)
            }
            _ => stmt.query_map(params![project, pattern], Self::parse_session),
        }
        .map_err(|e| SessionError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| SessionError::Io(e.to_string()))
    }
}
