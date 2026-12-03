use super::*;
use crate::storage::surreal::{time, Db};
use serde_json::json;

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

    fn read(&self, unread_only: bool, since: Option<String>) -> Result<Vec<Notification>, String> {
        let since = since
            .map(|at| at.parse().map(time))
            .transpose()
            .map_err(|e: chrono::ParseError| e.to_string())?;
        self.0.read().value(
            "SELECT VALUE data FROM entropy_notification WHERE (!$unread OR !data.read) AND ($since = NULL OR at >= $since) ORDER BY at, id",
            json!({"unread": unread_only, "since": since}),
        )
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
