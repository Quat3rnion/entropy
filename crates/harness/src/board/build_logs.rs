//! Keep large outputs out of board events, prompt history and list responses.
use super::{board_io, Board, BoardError};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

impl Board {
    pub(crate) fn save_build_logs(
        &self,
        attempt: &str,
        logs: &[(&str, &str, String)],
    ) -> Result<(), BoardError> {
        let mut db = self.lock()?;
        let tx = db.transaction().map_err(board_io)?;
        for (phase, status, output) in logs {
            let start = output.ceil_char_boundary(output.len().saturating_sub(4096));
            let preview = &output[start..];
            let preview = preview
                .trim_end_matches('\n')
                .rmatch_indices('\n')
                .nth(59)
                .map_or(preview, |(offset, _)| &preview[offset + 1..]);
            tx.execute(
                "INSERT INTO verification_logs(attempt_id,phase,status,preview,bytes,output)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![attempt, phase, status, preview, output.len() as i64, output],
            )
            .map_err(board_io)?;
        }
        tx.commit().map_err(board_io)
    }

    pub(crate) fn build_log_previews(&self, card: &str) -> Result<Vec<Value>, BoardError> {
        let db = self.lock()?;
        let mut stmt = db.prepare(
            "SELECT l.attempt_id,l.phase,l.status,l.preview,l.bytes FROM attempts a
             JOIN verification_logs l ON l.attempt_id=a.id WHERE a.card_id=?1
             ORDER BY a.rowid DESC, CASE l.phase WHEN 'candidate' THEN 0 WHEN 'base' THEN 1 ELSE 2 END"
        ).map_err(board_io)?;
        let rows = stmt.query_map([card], |row| {
            let preview: String = row.get(3)?;
            let bytes = row.get::<_, i64>(4)? as usize;
            Ok(json!({"attempt_id":row.get::<_,String>(0)?, "phase":row.get::<_,String>(1)?,
                "status":row.get::<_,String>(2)?, "truncated":bytes > preview.len(), "preview":preview, "bytes":bytes}))
        }).map_err(board_io)?;
        rows.collect::<Result<_, _>>().map_err(board_io)
    }

    pub(crate) fn build_log(
        &self,
        card: &str,
        attempt: &str,
        phase: &str,
    ) -> Result<Option<String>, BoardError> {
        self.lock()?
            .query_row(
                "SELECT l.output FROM verification_logs l JOIN attempts a ON a.id=l.attempt_id
             WHERE a.card_id=?1 AND a.id=?2 AND l.phase=?3",
                params![card, attempt, phase],
                |row| row.get(0),
            )
            .optional()
            .map_err(board_io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Attempt;
    use chrono::Utc;

    #[test]
    fn build_logs_survive_reopen_and_preserve_unicode_across_attempts() {
        let path = Board::scratch_db("build-logs");
        let board = Board::open(&path).unwrap();
        let project = board.create_project("Build logs").unwrap();
        let card = board.create_card(&project.id, "Build", "", 1, &[]).unwrap();
        let text = "界".repeat(2000);
        for attempt in ["older", "newer"] {
            board
                .insert_attempt(&Attempt {
                    id: attempt.into(),
                    card_id: card.id.clone(),
                    reserved_at: Utc::now(),
                    finished_at: Some(Utc::now()),
                })
                .unwrap();
            board
                .save_build_logs(attempt, &[("candidate", "passed", text.clone())])
                .unwrap();
        }
        drop(board);
        let board = Board::open(&path).unwrap();
        let rows = board.build_log_previews(&card.id).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["attempt_id"], "newer");
        assert_eq!(rows[0]["bytes"], 6000);
        assert_eq!(rows[0]["preview"].as_str().unwrap().len(), 4095);
        assert_eq!(
            board.build_log(&card.id, "older", "candidate").unwrap(),
            Some(text)
        );
    }
}
