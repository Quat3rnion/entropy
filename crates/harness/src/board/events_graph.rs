use super::*;

impl Board {
    pub fn events(&self, id: &str) -> Result<Vec<Event>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT seq, at, card_id, kind, detail FROM events
                 WHERE card_id = ?1 ORDER BY seq ASC",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![id], |row| {
                let at: String = row.get(1)?;
                Ok(Event {
                    seq: row.get(0)?,
                    at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    card_id: row.get(2)?,
                    kind: row.get(3)?,
                    detail: row.get(4)?,
                })
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    /// The time of the newest card event of each project, in one read that
    /// takes one indexed row for each card.
    pub(crate) fn latest_card_events(
        &self,
    ) -> Result<std::collections::HashMap<String, DateTime<Utc>>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT c.project_id, MAX((SELECT at FROM events e WHERE e.card_id = c.id
                                           ORDER BY e.seq DESC LIMIT 1))
                 FROM cards c GROUP BY c.project_id",
            )
            .map_err(board_io)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(board_io)?;
        let mut latest = std::collections::HashMap::new();
        for row in rows {
            let (project, at) = row.map_err(board_io)?;
            if let Some(at) = at {
                let at = at.parse().map_err(|_| BoardError::Corrupt(at.clone()))?;
                latest.insert(project, at);
            }
        }
        Ok(latest)
    }

    /// Stored card limits and recipe budgets by card id, in two reads.
    #[allow(clippy::type_complexity)]
    pub(crate) fn all_card_limits(
        &self,
    ) -> Result<
        (
            std::collections::BTreeMap<String, String>,
            std::collections::BTreeMap<String, f64>,
        ),
        BoardError,
    > {
        let conn = self.lock()?;
        let cards = conn
            .prepare("SELECT id, config FROM spending_cards")
            .map_err(board_io)?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(board_io)?
            .collect::<Result<_, _>>()
            .map_err(board_io)?;
        let recipes = conn
            .prepare("SELECT card_id, limit_usd FROM recipe_runs WHERE limit_usd IS NOT NULL")
            .map_err(board_io)?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
            })
            .map_err(board_io)?
            .collect::<Result<_, _>>()
            .map_err(board_io)?;
        Ok((cards, recipes))
    }

    pub fn all_events(&self) -> Result<Vec<Event>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT seq, at, card_id, kind, detail FROM events ORDER BY seq ASC")
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                let at: String = row.get(1)?;
                Ok(Event {
                    seq: row.get(0)?,
                    at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    card_id: row.get(2)?,
                    kind: row.get(3)?,
                    detail: row.get(4)?,
                })
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    /// A page of project events around a seq cursor. `after` returns events
    /// with a higher seq (forward polling); `before` returns the highest-seq
    /// events below the cursor (backfill); neither returns the newest page.
    /// The window never spans cards of another project.
    pub fn project_events(
        &self,
        project_id: &str,
        after: Option<i64>,
        before: Option<i64>,
        limit: i64,
    ) -> Result<ActivityPage, BoardError> {
        let conn = self.lock()?;
        let scope = "FROM events e JOIN cards c ON c.id = e.card_id WHERE c.project_id = ?1";
        let total: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) {scope}"),
                params![project_id],
                |row| row.get(0),
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let (bound, desc) = match (after, before) {
            (Some(cursor), _) => (format!(" AND e.seq > {cursor}"), false),
            (None, Some(cursor)) => (format!(" AND e.seq < {cursor}"), true),
            (None, None) => (String::new(), true),
        };
        let mut stmt = conn
            .prepare(&format!(
                "SELECT e.seq, e.at, e.card_id, e.kind, e.detail {scope}{bound}
                 ORDER BY e.seq {} LIMIT {limit}",
                if desc { "DESC" } else { "ASC" }
            ))
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                let at: String = row.get(1)?;
                Ok(Event {
                    seq: row.get(0)?,
                    at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    card_id: row.get(2)?,
                    kind: row.get(3)?,
                    detail: row.get(4)?,
                })
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let mut events: Vec<Event> = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))?;
        if desc {
            events.reverse();
        }
        // Window bounds: the returned events, or the cursor when the page is empty.
        // Saturating keeps i64::MAX / 0 cursors from wrapping.
        let lo = events
            .first()
            .map(|e| e.seq)
            .or(after.map(|a| a.saturating_add(1)))
            .unwrap_or(i64::MIN);
        let hi = events
            .last()
            .map(|e| e.seq)
            .or(before.map(|b| b.saturating_sub(1)))
            .unwrap_or(i64::MAX);
        let exists = |bound_sql: &str, edge: i64| -> Result<bool, BoardError> {
            let found: bool = conn
                .query_row(
                    &format!("SELECT EXISTS(SELECT 1 {scope} AND {bound_sql})"),
                    params![project_id, edge],
                    |row| row.get(0),
                )
                .map_err(|e| BoardError::Io(e.to_string()))?;
            Ok(found)
        };
        Ok(ActivityPage {
            events,
            total,
            has_older: exists("e.seq < ?2", lo)?,
            has_newer: exists("e.seq > ?2", hi)?,
        })
    }

    /// All cards in a project, newest first.
    pub fn cards(&self, project_id: &str) -> Result<Vec<Card>, BoardError> {
        Self::cards_in(&*self.lock()?, project_id)
    }

    pub(super) fn cards_in(conn: &Connection, project_id: &str) -> Result<Vec<Card>, BoardError> {
        let mut stmt = conn
            .prepare(
                "SELECT payload FROM cards WHERE project_id = ?1
                 ORDER BY priority DESC, created_at ASC",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                let payload: String = row.get(0)?;
                serde_json::from_str(&payload).map_err(|_| rusqlite::Error::InvalidQuery)
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    /// Read cards and every per-card decision input in one transaction.
    pub(crate) fn dispatch_snapshot(
        &self,
        project_id: &str,
        target: Option<&str>,
        manual: bool,
    ) -> Result<DispatchSnapshot, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(board_io)?;
        let cards = Self::cards_in(&tx, project_id)?;
        let finished: HashSet<_> = cards
            .iter()
            .filter(|c| matches!(c.status, CardStatus::Done | CardStatus::Archived))
            .map(|c| c.id.as_str())
            .collect();
        let mut candidates = Vec::new();
        let active_slots = best_of::active_slots(&tx, project_id)?;
        let mut awaiting_autonomous = HashSet::new();
        let mut best_of_active = HashSet::new();
        let mut pending_children = HashMap::new();
        for card in &cards {
            if target.is_some_and(|id| id != card.id)
                || card.recipe.is_some()
                || !matches!(card.status, CardStatus::Todo | CardStatus::Ready)
            {
                continue;
            }
            let children = Self::pending_children_in(&tx, &card.id)?;
            if !children.is_empty() {
                pending_children.insert(card.id.clone(), children);
                continue;
            }
            if card.status != CardStatus::Ready
                || card
                    .dependencies
                    .iter()
                    .any(|id| !finished.contains(id.as_str()))
            {
                continue;
            }
            if !manual && Self::awaits_autonomous_dispatch_in(&tx, project_id, &card.id)? {
                awaiting_autonomous.insert(card.id.clone());
            } else if best_of::active(&tx, &card.id)? {
                best_of_active.insert(card.id.clone());
            } else {
                candidates.push(&card.id);
            }
        }
        // Validate completion evidence only for eligible candidates. A bad
        // timestamp must not turn an unknown outcome into permission to run.
        let mut running_attempts = HashSet::new();
        if !candidates.is_empty() {
            let mut stmt = tx
                .prepare("SELECT card_id, payload FROM attempts WHERE card_id IN (SELECT value FROM json_each(?1))")
                .map_err(board_io)?;
            let mut rows = stmt
                .query([serde_json::json!(candidates).to_string()])
                .map_err(board_io)?;
            while let Some(row) = rows.next().map_err(board_io)? {
                let payload: String = row.get(1).map_err(board_io)?;
                let attempt: Attempt = serde_json::from_str(&payload)
                    .map_err(|_| BoardError::Io("invalid attempt record".into()))?;
                if attempt.finished_at.is_none() {
                    running_attempts.insert(row.get(0).map_err(board_io)?);
                }
            }
        }
        tx.commit().map_err(board_io)?;
        Ok(DispatchSnapshot {
            cards,
            active_slots,
            awaiting_autonomous,
            best_of_active,
            running_attempts,
            pending_children,
        })
    }

    pub(super) fn reaches(
        conn: &Connection,
        from: &str,
        target: &str,
        seen: &mut Vec<String>,
    ) -> bool {
        if from == target {
            return true;
        }
        if seen.iter().any(|s| s == from) {
            return false;
        }
        seen.push(from.to_string());
        let mut stmt = match conn.prepare(
            "SELECT dep_id FROM deps WHERE card_id=?1
             UNION ALL SELECT card_id FROM auto_triage_children WHERE source_id=?1",
        ) {
            Ok(stmt) => stmt,
            Err(_) => return false,
        };
        let deps: Vec<String> = stmt
            .query_map(params![from], |row| row.get(0))
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .collect();
        deps.into_iter()
            .any(|dep| Self::reaches(conn, &dep, target, seen))
    }

    /// Add an edge only when it cannot close a dependency cycle.
    pub fn add_dependency(&self, card_id: &str, dep_id: &str) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction()
            .map_err(|e| BoardError::Io(e.to_string()))?;
        best_of::require_idle(&tx, card_id)?;
        if Self::reaches(&tx, dep_id, card_id, &mut Vec::new()) {
            return Err(BoardError::Cycle(format!("{card_id} -> {dep_id}")));
        }
        tx.execute(
            "INSERT OR IGNORE INTO deps (card_id, dep_id) VALUES (?1, ?2)",
            params![card_id, dep_id],
        )
        .map_err(|e| BoardError::Io(e.to_string()))?;
        let mut card = Self::card_in(&tx, card_id)?;
        if !card.dependencies.iter().any(|d| d == dep_id) {
            card.dependencies.push(dep_id.to_string());
            Self::save(&tx, &card)?;
        }
        Self::event(&tx, card_id, "dependency.added", dep_id)?;
        tx.commit().map_err(|e| BoardError::Io(e.to_string()))?;
        Ok(())
    }

    /// Add a parent-to-child edge and gate ready work until the parent closes.
    pub fn link(&self, parent: &str, child: &str) -> Result<(), BoardError> {
        self.link_child(parent, child, false)
    }

    pub fn decompose(&self, parent_id: &str, child_id: &str) -> Result<(), BoardError> {
        self.link_child(parent_id, child_id, true)
    }

    pub(super) fn link_child(
        &self,
        parent: &str,
        child: &str,
        decomposition: bool,
    ) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let parent_card = Self::card_in(&tx, parent)?;
        let mut card = Self::card_in(&tx, child)?;
        Self::link_child_in(&tx, &parent_card, &mut card, decomposition, None)?;
        tx.commit().map_err(board_io)
    }

    pub(super) fn link_child_in(
        conn: &Connection,
        parent_card: &Card,
        card: &mut Card,
        decomposition: bool,
        actor: Option<&agent_writes::Actor<'_>>,
    ) -> Result<(), BoardError> {
        let parent = parent_card.id.as_str();
        let child = card.id.clone();
        let child = child.as_str();
        best_of::require_idle(conn, child)?;
        if card.status == CardStatus::Running {
            return Err(BoardError::RunningChild(child.to_string()));
        }
        if Self::reaches(conn, parent, child, &mut Vec::new()) {
            return Err(BoardError::Cycle(format!("{child} -> {parent}")));
        }
        let detail = actor.map(|a| a.detail(&format!("dependency {parent}")));
        let detail = detail.as_deref().unwrap_or(parent);
        let inserted = conn
            .execute(
                "INSERT OR IGNORE INTO deps (card_id, dep_id) VALUES (?1, ?2)",
                params![child, parent],
            )
            .map_err(board_io)?
            != 0;
        if inserted {
            card.dependencies.push(parent.to_string());
            Self::event(conn, child, "dependency.added", detail)?;
        }
        if decomposition {
            Self::event(conn, child, "dependency.decomposed", detail)?;
        }
        let waits = !parent_card.status.satisfies_dependency();
        let demote =
            card.status == CardStatus::Ready || (decomposition && card.status == CardStatus::Draft);
        if waits && demote {
            Self::move_card(conn, card, CardStatus::Todo, "dependency_wait", detail)?;
        } else if inserted {
            Self::save(conn, card)?;
            if waits {
                Self::event(conn, child, "dependency_wait", detail)?;
            }
        }
        Ok(())
    }

    pub fn unlink(&self, parent: &str, child: &str) -> Result<(), BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let mut card = Self::card_in(&tx, child)?;
        Self::unlink_in(&tx, parent, &mut card, None)?;
        tx.commit().map_err(board_io)
    }

    pub(super) fn unlink_in(
        conn: &Connection,
        parent: &str,
        card: &mut Card,
        actor: Option<&agent_writes::Actor<'_>>,
    ) -> Result<(), BoardError> {
        let child = card.id.clone();
        let removed = conn
            .execute(
                "DELETE FROM deps WHERE card_id = ?1 AND dep_id = ?2",
                params![child, parent],
            )
            .map_err(board_io)?;
        if removed != 0 {
            card.dependencies.retain(|dep| dep != parent);
            let detail = actor.map(|a| a.detail(&format!("dependency {parent}")));
            Self::event(
                conn,
                &child,
                "dependency.removed",
                detail.as_deref().unwrap_or(parent),
            )?;
            if !Self::promote_if_clear(conn, card)? {
                Self::save(conn, card)?;
            }
        }
        Ok(())
    }

    pub(super) fn release_children(conn: &Connection, parent: &str) -> Result<(), BoardError> {
        Self::release_children_in(conn, parent, None)
    }

    pub(super) fn release_children_in(
        conn: &Connection,
        parent: &str,
        actor: Option<&agent_writes::Actor<'_>>,
    ) -> Result<(), BoardError> {
        let ids = {
            let mut stmt = conn
                .prepare(
                    "SELECT cards.id FROM deps JOIN cards ON cards.id = deps.card_id
                 WHERE deps.dep_id = ?1 AND cards.status = 'todo'
                 ORDER BY cards.priority DESC, cards.created_at ASC, cards.id",
                )
                .map_err(board_io)?;
            let rows = stmt
                .query_map(params![parent], |row| row.get::<_, String>(0))
                .map_err(board_io)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(board_io)?
        };
        for id in ids {
            let mut child = Self::card_in(conn, &id)?;
            if let Some(actor) = actor {
                if child.project_id != actor.project {
                    continue;
                }
                agent_writes::require_idle(conn, &child)?;
            }
            if Self::promote_if_clear(conn, &mut child)? {
                if let Some(actor) = actor {
                    Self::event(
                        conn,
                        &id,
                        "board.agent_move",
                        &actor.detail(&format!("promoted after archiving dependency {parent}")),
                    )?;
                }
            }
        }
        Ok(())
    }

    pub fn ready_cards(&self, project_id: &str) -> Result<Vec<Card>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT payload FROM cards WHERE project_id = ?1 AND status = 'ready'
                 ORDER BY priority DESC, created_at ASC",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                let payload: String = row.get(0)?;
                serde_json::from_str(&payload).map_err(|_| rusqlite::Error::InvalidQuery)
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }
}
