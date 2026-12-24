use super::{ForgeLink, ForgeStore};
use crate::forge_feed::{delay, Access, Activity, FeedSettings, Person, PollState};
use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

type Result<T> = std::result::Result<T, String>;

fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub(super) fn initialize(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS forge_feed_settings (
            project TEXT PRIMARY KEY, payload TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS forge_feed_poll (
            card TEXT NOT NULL, item TEXT NOT NULL, next_at INTEGER NOT NULL,
            since INTEGER NOT NULL, quiet INTEGER NOT NULL,
            PRIMARY KEY(card,item)
         );
         CREATE TABLE IF NOT EXISTS forge_feed_rate (
            host TEXT PRIMARY KEY, next_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS forge_access (
            event TEXT PRIMARY KEY, payload TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS forge_activity (
            id TEXT PRIMARY KEY, card TEXT NOT NULL, project TEXT NOT NULL,
            at TEXT NOT NULL, payload TEXT NOT NULL, read INTEGER NOT NULL DEFAULT 0,
            pending INTEGER NOT NULL DEFAULT 1
         );
         CREATE INDEX IF NOT EXISTS forge_activity_card ON forge_activity(card, at);
         CREATE INDEX IF NOT EXISTS forge_activity_pending ON forge_activity(at) WHERE pending;",
    )
    .map_err(err)?;
    // Set when nothing of a delivered event waits any more. Rows of an older
    // release start unset.
    match conn.execute(
        "ALTER TABLE forge_activity ADD COLUMN settled INTEGER NOT NULL DEFAULT 0",
        [],
    ) {
        Err(error) if !error.to_string().contains("duplicate column") => return Err(err(error)),
        _ => {}
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS forge_activity_unsettled ON forge_activity(card)
         WHERE NOT pending AND NOT settled;",
    )
    .map_err(err)
}

/// One row that cannot be read must not stop the others.
fn parsed(id: &str, payload: &str) -> Option<Activity> {
    static LOGGED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
    serde_json::from_str(payload)
        .map_err(|error| {
            let mut logged = LOGGED.lock().unwrap_or_else(|err| err.into_inner());
            if logged.insert(id.to_owned()) {
                eprintln!("Skipped the damaged forge event {id}: {error}");
            }
        })
        .ok()
}

/// The card, project and event of each row of `sql`, which selects the card,
/// project, id and payload.
fn activity_rows(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<(String, String, Activity)>> {
    let mut stmt = conn.prepare(sql).map_err(err)?;
    let rows = stmt
        .query_map(params, |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    Ok(rows
        .into_iter()
        .filter_map(|(card, project, id, payload)| {
            parsed(&id, &payload).map(|event| (card, project, event))
        })
        .collect())
}

fn at(seconds: i64) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::from_timestamp(seconds, 0).ok_or(rusqlite::Error::InvalidQuery)
}

fn save_poll(conn: &Connection, card: &str, item: &str, row: &PollState) -> Result<()> {
    conn.execute(
        "INSERT INTO forge_feed_poll (card,item,next_at,since,quiet) VALUES (?1,?2,?3,?4,?5)
         ON CONFLICT (card,item) DO UPDATE SET next_at=excluded.next_at,
         since=excluded.since, quiet=excluded.quiet",
        params![
            card,
            item,
            row.next_at.timestamp(),
            row.since.timestamp(),
            row.quiet
        ],
    )
    .map_err(err)?;
    Ok(())
}

fn save_access(conn: &Connection, event: &str, access: &Access) -> Result<()> {
    conn.execute(
        "INSERT INTO forge_access VALUES (?1,?2)
         ON CONFLICT (event) DO UPDATE SET payload=excluded.payload",
        params![event, serde_json::to_string(access).map_err(err)?],
    )
    .map_err(err)?;
    Ok(())
}

impl ForgeStore {
    pub(crate) fn remember_published_link(&self, link: &ForgeLink) -> Result<()> {
        self.lock()?.execute(
            "INSERT OR IGNORE INTO forge_links
               (id,card_id,project_id,kind,gitlab_project,iid,web_url,title,state,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10)",
            params![link.id,link.card_id,link.project_id,link.kind.as_str(),link.gitlab_project,
                i64::try_from(link.iid).map_err(err)?,link.web_url,link.title,link.state,link.created_at.to_rfc3339()],
        ).map_err(err)?;
        Ok(())
    }

    pub(crate) fn feed_settings(&self, project: &str) -> Result<FeedSettings> {
        self.lock()?
            .query_row(
                "SELECT payload FROM forge_feed_settings WHERE project=?1",
                [project],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(err)?
            .map(|s| serde_json::from_str::<FeedSettings>(&s).map_err(err))
            .transpose()
            .map(|settings| {
                let settings = settings.unwrap_or_default();
                let mode = settings.mode();
                settings.with_mode(mode)
            })
    }

    pub(crate) fn save_feed_settings(&self, project: &str, settings: &FeedSettings) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(err)?;
        tx.execute(
            "INSERT INTO forge_feed_settings VALUES (?1,?2)
             ON CONFLICT (project) DO UPDATE SET payload=excluded.payload",
            params![project, serde_json::to_string(settings).map_err(err)?],
        )
        .map_err(err)?;
        tx.execute(
            "UPDATE forge_feed_poll SET next_at=0, quiet=0
             WHERE card IN (SELECT card_id FROM forge_links WHERE project_id=?1)",
            [project],
        )
        .map_err(err)?;
        tx.commit().map_err(err)
    }

    pub(crate) fn feed_poll(
        &self,
        card: &str,
        item: &str,
        created: DateTime<Utc>,
    ) -> Result<PollState> {
        self.lock()?
            .query_row(
                "SELECT next_at,since,quiet FROM forge_feed_poll WHERE card=?1 AND item=?2",
                params![card, item],
                |r| {
                    Ok(PollState {
                        next_at: at(r.get(0)?)?,
                        since: at(r.get(1)?)?,
                        quiet: r.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(err)
            .map(|row| {
                row.unwrap_or(PollState {
                    next_at: created,
                    since: created,
                    quiet: 0,
                })
            })
    }

    pub(crate) fn feed_rate_limited(&self, host: &str, now: DateTime<Utc>) -> Result<bool> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM forge_feed_rate WHERE host=?1 AND next_at>?2)",
                params![host, now.timestamp_millis()],
                |r| r.get(0),
            )
            .map_err(err)
    }

    pub(crate) fn defer_feed_host(&self, host: &str, next_at: DateTime<Utc>) -> Result<()> {
        self.lock()?
            .execute(
                "INSERT INTO forge_feed_rate VALUES (?1,?2)
             ON CONFLICT(host) DO UPDATE SET next_at=max(next_at,excluded.next_at)",
                params![host, next_at.timestamp_millis()],
            )
            .map_err(err)?;
        Ok(())
    }

    pub(crate) fn finish_feed_poll(
        &self,
        link: &ForgeLink,
        item: &str,
        mut row: PollState,
        now: DateTime<Utc>,
        interval: u32,
        state: Option<&str>,
        incomplete: bool,
        events: &[(Activity, Access)],
    ) -> Result<()> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(err)?;
        if !tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM forge_links WHERE id=?1)",
                [&link.id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(err)?
        {
            return Ok(());
        }
        let mut added = 0;
        if let Some(state) = state {
            tx.execute(
                "UPDATE forge_links SET state=?2,updated_at=?3 WHERE id=?1 AND state<>?2",
                params![link.id, state, now.to_rfc3339()],
            )
            .map_err(err)?;
        }
        for (event, access) in events {
            let new = tx.execute(
                "INSERT OR IGNORE INTO forge_activity (id,card,project,at,payload) VALUES (?1,?2,?3,?4,?5)",
                params![event.id, link.card_id, link.project_id, event.at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true), serde_json::to_string(event).map_err(err)?],
            ).map_err(err)?;
            if new > 0 {
                save_access(&tx, &event.id, access)?;
            }
            added += new;
        }
        // Keep a lookback for late-arriving records; the unique ID absorbs overlap.
        // After a read that failed, keep the start so that it is read again,
        // but not so far back that each poll grows without end.
        let back = if incomplete {
            row.since.max(now - TimeDelta::days(7))
        } else {
            now - TimeDelta::hours(1)
        };
        row.since = link.created_at.max(back);
        row.quiet = if added > 0 { 0 } else { (row.quiet + 1).min(4) };
        row.next_at = delay(now, interval, row.quiet.saturating_sub(1));
        save_poll(&tx, &link.card_id, item, &row)?;
        tx.commit().map_err(err)
    }

    pub(crate) fn fail_feed_poll(
        &self,
        link: &ForgeLink,
        item: &str,
        mut row: PollState,
        now: DateTime<Utc>,
        interval: u32,
    ) -> Result<()> {
        row.quiet = (row.quiet + 1).min(4);
        row.next_at = delay(now, interval, row.quiet);
        let conn = self.lock()?;
        save_poll(&conn, &link.card_id, item, &row)
    }

    pub(crate) fn pending_feed(&self) -> Result<Vec<(String, Activity)>> {
        let rows = activity_rows(
            &*self.lock()?,
            "SELECT card,project,id,payload FROM forge_activity WHERE pending ORDER BY at,rowid",
            [],
        )?;
        Ok(rows
            .into_iter()
            .map(|(card, _, event)| (card, event))
            .collect())
    }

    pub(crate) fn has_feed_event(&self, id: &str) -> Result<bool> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM forge_activity WHERE id=?1)",
                [id],
                |r| r.get(0),
            )
            .map_err(err)
    }

    pub(crate) fn finish_feed_delivery(&self, event: &str) -> Result<()> {
        // The access record stays until the review of handed over text ends it.
        self.lock()?
            .execute("UPDATE forge_activity SET pending=0 WHERE id=?1", [event])
            .map_err(err)?;
        Ok(())
    }

    /// The card, project and row of one event.
    pub(crate) fn feed_event(&self, id: &str) -> Result<Option<(String, String, Activity)>> {
        Ok(activity_rows(
            &*self.lock()?,
            "SELECT card,project,id,payload FROM forge_activity WHERE id=?1",
            [id],
        )?
        .pop())
    }

    /// Delivered events whose text can still wait for a model.
    pub(crate) fn handed_over_feed(&self) -> Result<Vec<(String, String, Activity)>> {
        activity_rows(
            &*self.lock()?,
            "SELECT a.card,a.project,a.id,a.payload FROM forge_access x
             JOIN forge_activity a ON a.id=x.event WHERE NOT a.pending",
            [],
        )
    }

    /// Delivered events without an access record that can still have text
    /// that waits.
    pub(crate) fn unrecorded_feed(&self) -> Result<Vec<(String, String, Activity)>> {
        activity_rows(
            &*self.lock()?,
            "SELECT card,project,id,payload FROM forge_activity
             WHERE NOT pending AND NOT settled AND id NOT IN (SELECT event FROM forge_access) ORDER BY card",
            [],
        )
    }

    pub(crate) fn add_feed_access(&self, event: &str, access: &Access) -> Result<()> {
        save_access(&*self.lock()?, event, access)
    }

    /// Nothing of this event waits any more, and it never will again: a run
    /// read it, or it was closed.
    pub(crate) fn settle_feed_event(&self, event: &str) -> Result<()> {
        self.settle_feed_events(&[event.to_owned()])
    }

    /// Settle these events in one transaction.
    pub(crate) fn settle_feed_events(&self, events: &[String]) -> Result<()> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(err)?;
        for event in events {
            tx.execute("DELETE FROM forge_access WHERE event=?1", [event])
                .map_err(err)?;
            tx.execute("UPDATE forge_activity SET settled=1 WHERE id=?1", [event])
                .map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    /// Whether the event is settled. A model never gets its kept text then.
    pub(crate) fn feed_settled(&self, event: &str) -> Result<bool> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM forge_activity WHERE id=?1 AND settled)",
                [event],
                |r| r.get(0),
            )
            .map_err(err)
    }

    /// Keep a refusal of a handed over event for good.
    pub(crate) fn refuse_feed_event(&self, event: &Activity) -> Result<()> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(err)?;
        tx.execute(
            "UPDATE forge_activity SET payload=?2,pending=0 WHERE id=?1",
            params![event.id, serde_json::to_string(event).map_err(err)?],
        )
        .map_err(err)?;
        tx.execute("DELETE FROM forge_access WHERE event=?1", [&event.id])
            .map_err(err)?;
        tx.commit().map_err(err)
    }

    pub(crate) fn drop_feed_event(&self, event: &str) -> Result<()> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(err)?;
        tx.execute("DELETE FROM forge_activity WHERE id=?1", [event])
            .map_err(err)?;
        tx.execute("DELETE FROM forge_access WHERE event=?1", [event])
            .map_err(err)?;
        tx.commit().map_err(err)
    }

    pub(crate) fn feed_access(&self, event: &str) -> Result<Option<Access>> {
        self.lock()?
            .query_row(
                "SELECT payload FROM forge_access WHERE event=?1",
                [event],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(err)?
            .map(|payload| serde_json::from_str(&payload).map_err(err))
            .transpose()
    }

    /// Keep the access facts and the present decision of a pending event.
    pub(crate) fn save_feed_decision(&self, event: &Activity, access: &Access) -> Result<()> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(err)?;
        save_access(&tx, &event.id, access)?;
        tx.execute(
            "UPDATE forge_activity SET payload=?2 WHERE id=?1",
            params![event.id, serde_json::to_string(event).map_err(err)?],
        )
        .map_err(err)?;
        tx.commit().map_err(err)
    }

    pub(crate) fn feed_activity(&self, card: &str) -> Result<Vec<Activity>> {
        let db = self.lock()?;
        let mut stmt = db
            .prepare(
                "SELECT id,payload,read FROM forge_activity WHERE card=?1 ORDER BY at DESC,rowid DESC",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([card], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            })
            .map_err(err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(err)?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, payload, read)| {
                parsed(&id, &payload).map(|mut event| {
                    event.read = read;
                    event
                })
            })
            .collect())
    }

    pub(crate) fn feed_unread(&self, card: &str) -> Result<u32> {
        self.lock()?
            .query_row(
                "SELECT count(*) FROM forge_activity WHERE card=?1 AND NOT read",
                [card],
                |r| r.get(0),
            )
            .map_err(err)
    }

    pub(crate) fn mark_feed_read(&self, card: &str, event: &str) -> Result<bool> {
        self.lock()?
            .execute(
                "UPDATE forge_activity SET read=1 WHERE card=?1 AND id=?2",
                [card, event],
            )
            .map(|n| n > 0)
            .map_err(err)
    }

    pub(crate) fn recent_feed_people(&self, project: &str) -> Result<Vec<Person>> {
        let db = self.lock()?;
        let mut stmt = db.prepare(
            "SELECT DISTINCT json_extract(payload,'$.item.host'),json_extract(payload,'$.author')
             FROM forge_activity WHERE project=?1 AND json_extract(payload,'$.author') IS NOT NULL
               AND json_extract(payload,'$.kind') IN ('comment','review_comment','changes_requested','approved')
             ORDER BY at DESC LIMIT 200",
        ).map_err(err)?;
        let rows = stmt
            .query_map([project], |r| {
                Ok(Person {
                    host: r.get(0)?,
                    username: r.get(1)?,
                })
            })
            .map_err(err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(err)
    }
}
