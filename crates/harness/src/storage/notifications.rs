use super::*;
use crate::storage::surreal::{time, Db};
use serde_json::json;

#[test]
fn embedded_cursor_continues_inside_equal_timestamps() {
    let dir = crate::controller::Controller::scratch("notification-ties");
    std::fs::create_dir_all(&dir).unwrap();
    crate::storage::configure(&dir, "surreal-embedded", &[]).unwrap();
    let secrets = crate::secret_store::SecretStore::open(&dir).unwrap();
    let storage = crate::storage::Storage::open(&dir, &secrets).unwrap();
    let store = SurrealStorage::new(storage.surreal.unwrap());
    let at = Utc::now();
    for id in ["note-c", "note-a", "note-b"] {
        store
            .insert(
                &Notification {
                    id: id.into(),
                    at,
                    kind: NotificationKind::Completed,
                    title: id.into(),
                    body: String::new(),
                    card_id: None,
                    session_id: None,
                    read: false,
                },
                false,
            )
            .unwrap();
    }
    let page = store
        .read(&NotificationQuery {
            unread_only: false,
            since: None,
            newest_first: true,
            limit: Some(2),
            before: Some(NotificationCursor {
                at,
                id: "note-b".into(),
            }),
        })
        .unwrap();
    assert_eq!(
        page.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
        ["note-a"]
    );
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[derive(Debug)]
pub(super) struct SurrealStorage(Db);

impl SurrealStorage {
    pub(super) fn new(db: Db) -> Self {
        Self(db)
    }

    fn insert(&self, notice: &Notification, once: bool) -> Result<(), String> {
        let statement = if once {
            "INSERT IGNORE INTO entropy_notification {id: type::record('entropy_notification', $key), at: $at, data: $notice} RETURN NONE"
        } else {
            "CREATE ONLY type::record('entropy_notification', $key) CONTENT {at: $at, data: $notice} RETURN NONE"
        };
        self.0.read().exec(
            statement,
            json!({"key":notice.id, "at":time(notice.at),"notice":notice}),
        )
    }
}

impl NotificationStorage for SurrealStorage {
    fn append(
        &self,
        kind: NotificationKind,
        title: &str,
        body: &str,
        card_id: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<Notification, String> {
        let notice = Notification {
            id: format!("note-{}", Uuid::new_v4()),
            at: Utc::now(),
            kind,
            title: title.into(),
            body: body.into(),
            card_id: card_id.map(str::to_owned),
            session_id: session_id.map(str::to_owned),
            read: false,
        };
        self.insert(&notice, false)?;
        Ok(notice)
    }

    fn read(&self, query: &NotificationQuery) -> Result<Vec<Notification>, String> {
        let since = query
            .since
            .as_ref()
            .map(|at| at.parse().map(time))
            .transpose()
            .map_err(|e: chrono::ParseError| e.to_string())?;
        // Equal timestamps fall back to id, so the order is total and pages never skip.
        let order = if query.newest_first {
            "ORDER BY at DESC, id DESC"
        } else {
            "ORDER BY at, id"
        };
        let limit = match query.limit {
            Some(limit) => format!(" LIMIT {limit}"),
            None => String::new(),
        };
        // The continuation is exclusive: only rows strictly older than the last
        // loaded (at, id) continue the page.
        let before = query.before.as_ref().map(|c| (time(c.at), c.id.clone()));
        let gate = if before.is_some() {
            " AND (at < $bat OR (at = $bat AND id < type::record('entropy_notification', $bid)))"
        } else {
            ""
        };
        self.0.read().value(
            &format!(
                "SELECT VALUE data FROM entropy_notification WHERE (!$unread OR !data.read) AND ($since = NULL OR at >= $since){gate} {order}{limit}"
            ),
            json!({"unread": query.unread_only, "since": since,
                   "bat": before.as_ref().map(|(at, _)| at.clone()),
                   "bid": before.as_ref().map(|(_, id)| id.clone())}),
        )
    }

    fn count(&self, unread_only: bool) -> Result<usize, String> {
        let cond = if unread_only { "!data.read" } else { "true" };
        let totals: Vec<usize> = self.0.read().value(
            &format!("SELECT VALUE count() FROM entropy_notification WHERE {cond} GROUP ALL"),
            json!({}),
        )?;
        Ok(totals.first().copied().unwrap_or(0))
    }

    fn has_forge_event(&self, event: &str) -> Result<bool, String> {
        self.0
            .read()
            .get::<Notification>("entropy_notification", &format!("forge-{event}"))
            .map(|row| row.is_some())
    }

    fn forge_event(&self, event: &str, card: &str, title: &str, quote: &str) -> Result<(), String> {
        self.insert(
            &Notification {
                id: format!("forge-{event}"),
                at: Utc::now(),
                kind: NotificationKind::Info,
                title: title.into(),
                body: quote.into(),
                card_id: Some(card.into()),
                session_id: None,
                read: false,
            },
            true,
        )
    }

    fn mark_read(&self, id: &str) -> Result<(), String> {
        self.0.read().exec(
            "UPDATE ONLY type::record('entropy_notification', $key) SET data.read=true RETURN NONE",
            json!({"key":id}),
        )
    }
}
