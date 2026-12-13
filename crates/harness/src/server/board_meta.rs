//! 3.01 batch board metadata: one bounded, project-scoped summary of every
//! card's owner and attempt count. The reads are fixed queries over the
//! project, independent of the card count, and a failed read is reported as
//! unavailable — never as an empty summary.
use super::*;
use rusqlite::params;
use std::collections::HashMap;

impl Api {
    pub(super) fn handle_board_meta(
        &self,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        let routes::Call { path, .. } = *call;
        let project = crate::server::query_param(path, "project").unwrap_or_default();
        let summary = match self.board_meta_summary(&project) {
            Ok(summary) => summary,
            Err(err) => {
                eprintln!("board meta read failed: {err}");
                return (
                    500,
                    json!({"error": "Board metadata is unavailable."}).to_string(),
                );
            }
        };
        let total = summary.len();
        ok(json!({
            "project": project,
            "total": total,
            "cards": summary,
        }))
    }

    /// One entry per card of the project: the delegated owner (empty when the
    /// card is not delegated) and the attempt count. Three bounded queries,
    /// each a single pass scoped to the project.
    fn board_meta_summary(&self, project: &str) -> Result<serde_json::Map<String, Value>, String> {
        let conn = self
            .controller
            .board
            .conn_for_events()
            .map_err(|err| err.to_string())?;
        let card_ids: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT id FROM cards WHERE project_id = ?1 ORDER BY rowid")
                .map_err(|err| err.to_string())?;
            let rows = stmt
                .query_map(params![project], |row| row.get::<_, String>(0))
                .map_err(|err| err.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|err| err.to_string())?
        };
        let owners: HashMap<String, String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT a.card_id, json_extract(a.payload, '$.spec.owner')
                     FROM delegated_assignments a JOIN cards c ON c.id = a.card_id
                     WHERE c.project_id = ?1",
                )
                .map_err(|err| err.to_string())?;
            let rows = stmt
                .query_map(params![project], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    ))
                })
                .map_err(|err| err.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|err| err.to_string())?
                .into_iter()
                .collect()
        };
        let counts: HashMap<String, u64> = {
            let mut stmt = conn
                .prepare(
                    "SELECT a.card_id, COUNT(*) FROM attempts a
                     JOIN cards c ON c.id = a.card_id
                     WHERE c.project_id = ?1 GROUP BY a.card_id",
                )
                .map_err(|err| err.to_string())?;
            let rows = stmt
                .query_map(params![project], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64))
                })
                .map_err(|err| err.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|err| err.to_string())?
                .into_iter()
                .collect()
        };
        let mut cards = serde_json::Map::new();
        for card_id in &card_ids {
            cards.insert(
                card_id.clone(),
                json!({
                    "owner": owners.get(card_id).cloned().unwrap_or_default(),
                    "attempts": counts.get(card_id).copied().unwrap_or(0),
                }),
            );
        }
        Ok(cards)
    }
}
