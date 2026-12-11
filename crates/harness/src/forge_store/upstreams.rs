//! Storage for operator-managed secondary forge upstreams. The primary stays
//! the derived enrolled-origin path and is never stored here.

use super::ForgeStore;
use rusqlite::{params, Connection};

type Result<T> = std::result::Result<T, String>;

fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// One stored secondary upstream. `role` holds the canonical, comma-joined,
/// sorted role set. Identity is (project_id, platform, host, repository);
/// host and repository are already canonical.
#[derive(Debug, Clone)]
pub(crate) struct StoredUpstream {
    pub id: String,
    pub project_id: String,
    pub platform: String,
    pub host: String,
    pub repository: String,
    pub role: String,
    pub created_at: String,
}

/// ForgeStore has no versioned migration ledger; its pattern is an idempotent
/// `CREATE TABLE IF NOT EXISTS` on open, the same one the feed tables use.
pub(super) fn initialize(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS project_upstreams (
             id TEXT PRIMARY KEY, project_id TEXT NOT NULL, platform TEXT NOT NULL,
             host TEXT NOT NULL, repository TEXT NOT NULL, role TEXT NOT NULL,
             created_at TEXT NOT NULL,
             UNIQUE (project_id, platform, host, repository)
         );",
    )
    .map_err(err)
}

impl ForgeStore {
    pub(crate) fn upstreams_for_project(&self, project_id: &str) -> Result<Vec<StoredUpstream>> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, project_id, platform, host, repository, role, created_at
                 FROM project_upstreams WHERE project_id = ?1 ORDER BY created_at, id",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                Ok(StoredUpstream {
                    id: row.get(0)?,
                    project_id: row.get(1)?,
                    platform: row.get(2)?,
                    host: row.get(3)?,
                    repository: row.get(4)?,
                    role: row.get(5)?,
                    created_at: row.get(6)?,
                })
            })
            .map_err(err)?;
        let mut stored = Vec::new();
        for row in rows {
            stored.push(row.map_err(err)?);
        }
        Ok(stored)
    }

    /// Insert one secondary. `Ok(None)` means the identity is already
    /// registered (UNIQUE project_id, platform, host, repository).
    pub(crate) fn insert_project_upstream(
        &self,
        row: &StoredUpstream,
    ) -> Result<Option<StoredUpstream>> {
        let changed = self
            .lock()?
            .execute(
                "INSERT INTO project_upstreams
                   (id, project_id, platform, host, repository, role, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (project_id, platform, host, repository) DO NOTHING",
                params![
                    row.id,
                    row.project_id,
                    row.platform,
                    row.host,
                    row.repository,
                    row.role,
                    row.created_at
                ],
            )
            .map_err(err)?;
        Ok((changed > 0).then(|| row.clone()))
    }

    pub(crate) fn delete_project_upstream(&self, project_id: &str, id: &str) -> Result<bool> {
        let changed = self
            .lock()?
            .execute(
                "DELETE FROM project_upstreams WHERE project_id = ?1 AND id = ?2",
                params![project_id, id],
            )
            .map_err(err)?;
        Ok(changed > 0)
    }
}
