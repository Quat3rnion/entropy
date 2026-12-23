use super::*;
use crate::storage::surreal::{composite, time, Db, Failure};
use serde_json::json;

const ENTRY: &str = "entropy_memory_entry";
const LINK: &str = "entropy_memory_link";

#[derive(Debug)]
pub(super) struct SurrealStorage(Db);

impl SurrealStorage {
    pub(super) fn new(db: Db) -> Self {
        Self(db)
    }
}

impl From<Failure> for MemoryError {
    fn from(error: Failure) -> Self {
        Self::Io(error.0)
    }
}

fn link_id(from: &str, to: &str, kind: LinkKind) -> String {
    let kind = serde_json::to_value(kind).expect("link kind is serializable");
    composite(&[from, to, kind.as_str().expect("link kind is a string")])
}

impl SurrealStorage {
    fn save(
        &self,
        entry: &MemoryEntry,
        expected: Option<DateTime<Utc>>,
    ) -> Result<MemoryEntry, MemoryError> {
        SqliteMemoryGraphStore::validate(entry)?;
        self.0.transaction(|tx| {
            let mut stored = entry.clone();
            stored.title = entry.title.trim().into();
            if stored.id.trim().is_empty() {
                stored.id = format!("mem-{}", Uuid::new_v4());
            }
            let old = tx.get::<MemoryEntry>(ENTRY, &stored.id).map_err(MemoryError::Io)?;
            SqliteMemoryGraphStore::check_expected(&stored.id, old.as_ref(), expected)?;
            if let Some(old) = old {
                stored.created_at = old.created_at;
                stored.access_count = old.access_count;
                stored.last_accessed = old.last_accessed;
            }
            stored.updated_at = Utc::now();
            tx.exec("UPSERT ONLY type::record('entropy_memory_entry', $id) SET data=$data, at=$at RETURN NONE",
                json!({"id":stored.id,"data":stored,"at":time(stored.updated_at)})).map_err(MemoryError::Io)?;
            Ok(stored)
        })
    }
}

impl MemoryGraphStorage for SurrealStorage {
    fn upsert(&self, entry: &MemoryEntry) -> Result<MemoryEntry, MemoryError> {
        self.save(entry, None)
    }

    fn replace(
        &self,
        entry: &MemoryEntry,
        expected_updated_at: DateTime<Utc>,
    ) -> Result<MemoryEntry, MemoryError> {
        self.save(entry, Some(expected_updated_at))
    }

    fn get(&self, id: &str) -> Result<Option<MemoryEntry>, MemoryError> {
        self.0.read().get(ENTRY, id).map_err(MemoryError::Io)
    }

    fn list(&self, filter: &MemoryFilter) -> Result<Vec<MemoryEntry>, MemoryError> {
        let mut sql = String::from(
            "SELECT VALUE data FROM entropy_memory_entry WHERE
             ($inactive OR data.status='active') AND ($scope=NULL OR data.scope.type=$scope AND ($scope_id=NULL OR data.scope.id=$scope_id))
             AND ($kind=NULL OR data.kind=$kind) AND ($tag=NULL OR $tag IN data.tags)
             ORDER BY at DESC, id",
        );
        if filter.limit > 0 {
            sql.push_str(" LIMIT $limit");
        }
        let (scope, scope_id) = filter
            .scope
            .as_ref()
            .map(|s| {
                let (kind, id) = s.parts();
                (Some(kind), id)
            })
            .unwrap_or_default();
        self.0
            .read()
            .value(
                &sql,
                json!({
                    "inactive":filter.include_inactive, "scope":scope, "scope_id":scope_id,
                    "kind":filter.kind,"tag":filter.tag,"limit":filter.limit.min(i64::MAX as usize),
                }),
            )
            .map_err(MemoryError::Io)
    }

    fn touch(&self, id: &str) -> Result<(), MemoryError> {
        self.0.transaction(|tx| {
            let entry: Option<MemoryEntry> = tx.value(
                "UPDATE ONLY type::record('entropy_memory_entry', $id)
                 SET data.access_count=data.access_count+1, data.last_accessed=$now RETURN VALUE data",
                json!({"id":id,"now":Utc::now()}),
            ).map_err(MemoryError::Io)?;
            entry.map(|_| ()).ok_or_else(|| MemoryError::NotFound(id.into()))
        })
    }

    fn touch_many(&self, ids: &[String]) -> Result<(), MemoryError> {
        if ids.is_empty() {
            return Ok(());
        }
        self.0.transaction(|tx| {
            for id in ids {
                let entry: Option<MemoryEntry> = tx.value(
                    "UPDATE ONLY type::record('entropy_memory_entry', $id)
                     SET data.access_count=data.access_count+1, data.last_accessed=$now RETURN VALUE data",
                    json!({"id":id,"now":Utc::now()}),
                )
                .map_err(MemoryError::Io)?;
                entry.ok_or_else(|| MemoryError::NotFound(id.clone()))?;
            }
            Ok(())
        })
    }

    fn delete(&self, id: &str) -> Result<(), MemoryError> {
        self.0.transaction(|tx| {
            tx.exec(
                "DELETE entropy_memory_link WHERE data.from=$id OR data.to=$id RETURN NONE;
             DELETE ONLY type::record('entropy_memory_entry', $id) RETURN NONE;",
                json!({"id":id}),
            )
            .map_err(MemoryError::Io)
        })
    }

    fn link(&self, link: &MemoryLink) -> Result<MemoryLink, MemoryError> {
        if link.from == link.to {
            return Err(MemoryError::Invalid(
                "cannot link an entry to itself".into(),
            ));
        }
        if !(0.0..=1.0).contains(&link.weight) {
            return Err(MemoryError::Invalid(
                "link weight must be between 0 and 1".into(),
            ));
        }
        if link.note.chars().count() > 500 {
            return Err(MemoryError::Invalid("link note is too long".into()));
        }
        self.0.transaction(|tx| {
            for endpoint in [&link.from, &link.to] {
                if tx
                    .get::<MemoryEntry>(ENTRY, endpoint)
                    .map_err(MemoryError::Io)?
                    .is_none()
                {
                    return Err(MemoryError::Invalid(
                        "both link endpoints must exist".into(),
                    ));
                }
            }
            let mut stored = link.clone();
            if stored.created_at.timestamp() == 0 {
                stored.created_at = Utc::now();
            }
            let id = link_id(&link.from, &link.to, link.kind);
            let mut row = stored.clone();
            if let Some(previous) = tx.get::<MemoryLink>(LINK, &id).map_err(MemoryError::Io)? {
                row.created_at = previous.created_at;
            }
            tx.upsert(LINK, &id, &row).map_err(MemoryError::Io)?;
            Ok(stored)
        })
    }

    fn unlink(&self, from: &str, to: &str, kind: LinkKind) -> Result<(), MemoryError> {
        self.0.transaction(|tx| {
            tx.exec(
                "DELETE ONLY type::record('entropy_memory_link', $id) RETURN NONE",
                json!({"id":link_id(from,to,kind)}),
            )
            .map_err(MemoryError::Io)
        })
    }

    fn links(&self, id: &str, direction: LinkDirection) -> Result<Vec<MemoryLink>, MemoryError> {
        let sql = match direction {
            LinkDirection::Outgoing => "SELECT VALUE data FROM entropy_memory_link WHERE data.from=$id ORDER BY data.weight DESC, data.to, data.kind",
            LinkDirection::Incoming => "SELECT VALUE data FROM entropy_memory_link WHERE data.to=$id ORDER BY data.weight DESC, data.from, data.kind",
            LinkDirection::Both => "SELECT VALUE data FROM entropy_memory_link WHERE data.from=$id OR data.to=$id ORDER BY data.weight DESC, data.from, data.to, data.kind",
        };
        self.0
            .read()
            .value(sql, json!({"id":id}))
            .map_err(MemoryError::Io)
    }

    fn read_links(&self) -> Result<Vec<MemoryLink>, MemoryError> {
        self.0
            .read()
            .value(
                "SELECT VALUE data FROM entropy_memory_link ORDER BY data.weight DESC, id",
                json!({}),
            )
            .map_err(MemoryError::Io)
    }

    fn record_dream(&self, run: &DreamRun) -> Result<(), MemoryError> {
        self.0
            .read()
            .exec(
                "CREATE ONLY type::record('entropy_dream', $id) SET data=$run, at=$at RETURN NONE",
                json!({"id":run.id,"run":run,"at":time(run.created_at)}),
            )
            .map_err(MemoryError::Io)
    }

    fn dreams(&self, limit: usize) -> Result<Vec<DreamRun>, MemoryError> {
        let mut sql = String::from("SELECT VALUE data FROM entropy_dream ORDER BY at DESC, id");
        if limit > 0 {
            sql.push_str(" LIMIT $limit");
        }
        self.0
            .read()
            .value(&sql, json!({"limit":limit.min(i64::MAX as usize)}))
            .map_err(MemoryError::Io)
    }

    fn count_links(&self) -> Result<usize, MemoryError> {
        self.0
            .read()
            .value::<Vec<usize>>(
                "SELECT VALUE count() FROM entropy_memory_link GROUP ALL",
                json!({}),
            )
            .map(|rows| rows.first().copied().unwrap_or_default())
            .map_err(MemoryError::Io)
    }
}
