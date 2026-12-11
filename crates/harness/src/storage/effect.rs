use super::*;
use crate::storage::surreal::Db;
use serde_json::json;

const TABLE: &str = "entropy_effect";

#[derive(Debug)]
pub(super) struct SurrealStorage(Db);

impl SurrealStorage {
    pub(super) fn new(db: Db) -> Self {
        Self(db)
    }
}

impl EffectStorage for SurrealStorage {
    fn begin(&self, key: &str, intent_id: &str) -> Result<EffectBegin, String> {
        self.0.transaction(|tx| {
            if let Some(record) = tx.get(TABLE, key)? {
                return Ok(EffectBegin::Existing(record));
            }
            let record = EffectRecord {
                key: key.into(),
                intent_id: intent_id.into(),
                status: EffectStatus::Pending,
                result_ref: None,
                created_at: Utc::now(),
                completed_at: None,
            };
            tx.create(TABLE, key, &record)?;
            Ok(EffectBegin::Inserted(record))
        })
    }

    fn finish(&self, key: &str, result_ref: &str, status: &str) -> Result<EffectRecord, String> {
        if result_ref.trim().is_empty() {
            return Err("effect ledger: downstream reference must not be empty".into());
        }
        self.0.transaction(|tx| {
            let mut record: EffectRecord = tx.get(TABLE, key)?.ok_or_else(|| unknown_key(key))?;
            if record.status == EffectStatus::Pending {
                record.status = if status == "completed" {
                    EffectStatus::Completed
                } else {
                    EffectStatus::Reconciled
                };
                record.result_ref = Some(result_ref.into());
                record.completed_at = Some(Utc::now());
                tx.exec(
                    "UPDATE ONLY type::record('entropy_effect', $key) SET data=$record RETURN NONE",
                    json!({"key": key, "record": record}),
                )?;
            }
            Ok(record)
        })
    }

    fn get(&self, key: &str) -> Result<Option<EffectRecord>, String> {
        self.0.read().get(TABLE, key)
    }
}
