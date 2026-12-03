use super::*;
use crate::storage::surreal::{Db, Failure};
use serde_json::json;

const ITEMS: &str = "entropy_memory_item";
const HISTORY: &str = "entropy_memory_history";

#[derive(Debug)]
pub(super) struct SurrealStorage(Db);

impl SurrealStorage {
    pub(super) fn new(db: Db) -> Self {
        Self(db)
    }
}

impl From<Failure> for MemoryError {
    fn from(error: Failure) -> Self {
        Self::Backend(error.0)
    }
}

fn visible(scope: &MemoryScope, project: &str, user: &str, global: bool) -> bool {
    match scope {
        MemoryScope::Global => global,
        MemoryScope::Project { project: owner } => owner == project,
        MemoryScope::Private {
            project: owner,
            user: reader,
        } => owner == project && reader == user,
    }
}

impl MemoryStorage for SurrealStorage {
    fn insert(
        &self,
        scope: MemoryScope,
        source: &str,
        text: &str,
    ) -> Result<MemoryEntry, MemoryError> {
        let entry = MemoryEntry {
            id: Uuid::new_v4().to_string(),
            scope,
            source: source.into(),
            revision: 1,
            text: text.into(),
        };
        self.0.transaction(|tx| {
            let seq = tx.next(ITEMS).map_err(MemoryError::Backend)?;
            tx.exec(
                "CREATE ONLY type::record('entropy_memory_item', $id) SET data=$data, seq=$seq RETURN NONE",
                json!({"id":entry.id, "seq":seq, "data":entry}),
            ).map_err(MemoryError::Backend)
        })?;
        Ok(entry)
    }

    fn change(
        &self,
        project: &str,
        user: &str,
        selection: EditableScope,
        id: &str,
        revision: i64,
        correction: Option<(&str, &str)>,
    ) -> Result<Option<MemoryEntry>, MemoryError> {
        self.0.transaction(|tx| {
            let mut entry: MemoryEntry = tx.get(ITEMS, id).map_err(MemoryError::Backend)?
                .filter(|entry: &MemoryEntry| match selection {
                    EditableScope::Global => entry.scope == MemoryScope::Global,
                    EditableScope::Local => visible(&entry.scope, project, user, false),
                }).ok_or(MemoryError::NotFound)?;
            if entry.revision != revision {
                return Err(MemoryError::Conflict);
            }
            if let Some((source, text)) = correction {
                entry.revision += 1;
                entry.source = source.into();
                entry.text = text.into();
                tx.exec(
                    "UPDATE ONLY type::record('entropy_memory_item', $id) SET data=$data RETURN NONE",
                    json!({"id":id,"data":entry}),
                ).map_err(MemoryError::Backend)?;
                Ok(Some(entry))
            } else {
                tx.exec("DELETE ONLY type::record('entropy_memory_item', $id) RETURN NONE", json!({"id":id}))
                    .map_err(MemoryError::Backend)?;
                Ok(None)
            }
        })
    }

    fn inspect(
        &self,
        project: &str,
        user: &str,
        id: &str,
    ) -> Result<Option<MemoryEntry>, MemoryError> {
        self.0
            .read()
            .get(ITEMS, id)
            .map(|value| {
                value.filter(|entry: &MemoryEntry| visible(&entry.scope, project, user, true))
            })
            .map_err(MemoryError::Backend)
    }

    fn context(&self, project: &str, user: &str) -> Result<Vec<MemoryEntry>, MemoryError> {
        self.0.read().value(
            "SELECT VALUE data FROM entropy_memory_item WHERE data.scope.kind='global' OR
             (data.scope.project=$project AND (data.scope.kind='project' OR (data.scope.kind='private' AND data.scope.user=$user)))
             ORDER BY seq", json!({"project":project,"user":user}),
        ).map_err(MemoryError::Backend)
    }

    fn append_history(
        &self,
        project: &str,
        user: &str,
        session: &str,
        text: &str,
    ) -> Result<SessionHistory, MemoryError> {
        let entry = SessionHistory {
            id: Uuid::new_v4().to_string(),
            session: session.into(),
            revision: 1,
            text: text.into(),
        };
        self.0.transaction(|tx| {
            let seq = tx.next(HISTORY).map_err(MemoryError::Backend)?;
            tx.exec(
                "CREATE ONLY type::record('entropy_memory_history', $id) SET data=$data, seq=$seq, project=$project, owner=$user RETURN NONE",
                json!({"id":entry.id,"data":entry,"seq":seq,"project":project,"user":user}),
            ).map_err(MemoryError::Backend)
        })?;
        Ok(entry)
    }

    fn search_history(
        &self,
        project: &str,
        user: &str,
        needle: &str,
    ) -> Result<Vec<SessionHistory>, MemoryError> {
        self.0.read().value(
            "SELECT VALUE data FROM entropy_memory_history WHERE project=$project AND owner=$user AND string::contains(data.text,$needle) ORDER BY seq",
            json!({"project":project,"user":user,"needle":needle}),
        ).map_err(MemoryError::Backend)
    }

    fn inspect_history(
        &self,
        project: &str,
        user: &str,
        id: &str,
    ) -> Result<Option<SessionHistory>, MemoryError> {
        self.0.read().value(
            "SELECT VALUE data FROM ONLY type::record('entropy_memory_history', $id) WHERE project=$project AND owner=$user",
            json!({"id":id,"project":project,"user":user}),
        ).map_err(MemoryError::Backend)
    }

    fn change_history(
        &self,
        project: &str,
        user: &str,
        id: &str,
        revision: i64,
        text: Option<&str>,
    ) -> Result<Option<SessionHistory>, MemoryError> {
        self.0.transaction(|tx| {
            let mut entry: SessionHistory = tx.value::<Option<_>>(
                "SELECT VALUE data FROM ONLY type::record('entropy_memory_history', $id) WHERE project=$project AND owner=$user",
                json!({"id":id,"project":project,"user":user}),
            ).map_err(MemoryError::Backend)?.ok_or(MemoryError::NotFound)?;
            if entry.revision != revision {
                return Err(MemoryError::Conflict);
            }
            if let Some(text) = text {
                entry.revision += 1;
                entry.text = text.into();
                tx.exec("UPDATE ONLY type::record('entropy_memory_history', $id) SET data=$data RETURN NONE",
                    json!({"id":id,"data":entry})).map_err(MemoryError::Backend)?;
                Ok(Some(entry))
            } else {
                tx.exec("DELETE ONLY type::record('entropy_memory_history', $id) RETURN NONE", json!({"id":id}))
                    .map_err(MemoryError::Backend)?;
                Ok(None)
            }
        })
    }
}
