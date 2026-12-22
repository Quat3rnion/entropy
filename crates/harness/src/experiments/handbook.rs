//! Project-scoped offline references. Store the index and activation pointer
//! in the documentation database, not in the dispatcher's board transaction.
use super::*;
use crate::docs_cache;
use std::collections::BTreeSet;

pub mod skills;
pub mod updates;

fn initialize(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS amd_snapshots(
            project TEXT NOT NULL, id TEXT NOT NULL, payload TEXT NOT NULL,
            created INTEGER NOT NULL, PRIMARY KEY(project,id));
        CREATE TABLE IF NOT EXISTS amd_heads(
            project TEXT PRIMARY KEY, snapshot TEXT NOT NULL, policy TEXT, due INTEGER);
        CREATE VIRTUAL TABLE IF NOT EXISTS amd_index USING fts5(
            project UNINDEXED, snapshot UNINDEXED, target UNINDEXED, kind UNINDEXED,
            source UNINDEXED, revision UNINDEXED, title, body);
    ",
    )
    .map_err(db)
}

fn current(conn: &Connection, project: &str) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT snapshot FROM amd_heads WHERE project=?1",
        [project],
        |r| r.get(0),
    )
    .optional()
    .map_err(db)
}

pub(super) fn active(c: &Controller, project: &str) -> Result<String, String> {
    let conn = c.docs.lock()?;
    current(&conn, project)?.ok_or_else(|| "No active handbook.".into())
}

pub(super) fn ensure(c: &Controller, project: &str) -> Result<(), String> {
    {
        let conn = c.docs.lock()?;
        initialize(&conn)?;
        if current(&conn, project)?.is_some() {
            return Ok(());
        }
    }
    activate(c, project, None, &json!({"version":1}), None).map(|_| ())
}

fn sha(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn payload(c: &Controller, project: &str, id: &str) -> Result<Value, String> {
    let raw: String = c
        .docs
        .lock()?
        .query_row(
            "SELECT payload FROM amd_snapshots WHERE project=?1 AND id=?2",
            params![project, id],
            |r| r.get(0),
        )
        .map_err(|_| "Unknown handbook snapshot.")?;
    if sha(&raw) != id {
        return Err("Corrupt handbook snapshot.".into());
    }
    serde_json::from_str(&raw).map_err(db)
}

fn activate(
    c: &Controller,
    project: &str,
    expected: Option<&str>,
    snapshot: &Value,
    approved_source: Option<&str>,
) -> Result<String, String> {
    let mut snapshot = snapshot.clone();
    snapshot["builtin"] =
        serde_json::from_str(include_str!("handbook/gfx1151.json")).map_err(db)?;
    let raw = serde_json::to_string(&snapshot).map_err(db)?;
    let id = sha(&raw);
    let mut conn = c.docs.lock()?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db)?;
    if current(&tx, project)?.as_deref() != expected {
        return Err("The handbook changed during refresh.".into());
    }
    if let Some(policy) = approved_source {
        let valid: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM amd_heads WHERE project=?1 AND policy=?2)",
                params![project, policy],
                |r| r.get(0),
            )
            .map_err(db)?;
        if !valid {
            return Err("The source approval changed during refresh.".into());
        }
    }
    let inserted = tx
        .execute(
            "INSERT OR IGNORE INTO amd_snapshots VALUES(?1,?2,?3,?4)",
            params![project, id, raw, Utc::now().timestamp()],
        )
        .map_err(db)?;
    if inserted == 1 {
        let mut index = tx
            .prepare(
                "INSERT INTO amd_index(project,snapshot,target,kind,source,revision,title,body)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            )
            .map_err(db)?;
        for rows in [
            &snapshot["builtin"],
            &snapshot["kit"]["documents"],
            &snapshot["update"]["documents"],
        ] {
            if rows.is_null() {
                continue;
            }
            for doc in rows.as_array().ok_or("Invalid handbook document list.")? {
                let kind = field(doc, "kind")?;
                if !matches!(kind, "vendor" | "measured" | "procedure") {
                    return Err("Unclassified handbook source.".into());
                }
                index
                    .execute(params![
                        project,
                        id,
                        field(doc, "target")?,
                        kind,
                        field(doc, "source")?,
                        field(doc, "revision")?,
                        field(doc, "title")?,
                        field(doc, "body")?
                    ])
                    .map_err(db)?;
            }
        }
    }
    tx.execute(
        "INSERT INTO amd_heads(project,snapshot) VALUES(?1,?2) ON CONFLICT(project)
        DO UPDATE SET snapshot=excluded.snapshot",
        params![project, id],
    )
    .map_err(db)?;
    tx.commit().map_err(db)?;
    Ok(id)
}

pub(super) fn query(c: &Controller, project: &str, request: &Value) -> Result<Value, String> {
    let snapshot = match request.get("snapshot") {
        Some(v) => v.as_str().ok_or("Invalid snapshot.")?.to_string(),
        None => active(c, project)?,
    };
    if request["op"] == "check_command" {
        let args: Vec<String> = serde_json::from_value(request["argv"].clone()).map_err(db)?;
        let data = payload(c, project, &snapshot)?;
        if !data["kit"].is_object() {
            return Err("Import and verify the Loom skills first.".into());
        }
        skills::check_command(&data["kit"], &args)?;
        return Ok(json!({"snapshot":snapshot,"compatible":true}));
    }
    let target = field(request, "target")?;
    let text = field(request, "query")?;
    if text.len() > 500 {
        return Err("Search query exceeds 500 bytes.".into());
    }
    let expr = docs_cache::search::match_expression(text);
    if expr.is_empty() {
        return Err("Enter a searchable term.".into());
    }
    let conn = c.docs.lock()?;
    let known: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM amd_snapshots WHERE project=?1 AND id=?2)",
            params![project, snapshot],
            |r| r.get(0),
        )
        .map_err(db)?;
    if !known {
        return Err("Unknown handbook snapshot.".into());
    }
    let mut stmt = conn
        .prepare(
            "SELECT title,kind,source,revision,snippet(amd_index,7,'','', ' ... ',60)
        FROM amd_index WHERE project=?1 AND snapshot=?2 AND target=?3 AND amd_index MATCH ?4
        ORDER BY rank,rowid LIMIT 12",
        )
        .map_err(db)?;
    let hits=stmt.query_map(params![project,snapshot,target,expr],|r|{
        Ok(json!({"target":target,"title":r.get::<_,String>(0)?,"kind":r.get::<_,String>(1)?,
            "source":r.get::<_,String>(2)?,"revision":r.get::<_,String>(3)?,"body":r.get::<_,String>(4)?}))
    }).map_err(db)?.collect::<Result<Vec<_>,_>>().map_err(db)?;
    Ok(json!({"snapshot":snapshot,"untrusted_data":true,"hits":hits}))
}

impl Controller {
    /// Only the local controller owner can select executable paths and mirrors.
    pub fn manage_handbook(
        &self,
        token: &str,
        project: &str,
        request: Value,
    ) -> Result<Value, String> {
        let actor = self.auth.require(token, Role::Owner)?;
        self.board.project(project).map_err(db)?;
        {
            let board = self.board.conn_for_events().map_err(db)?;
            schema(&board)?;
            authorize(&board, project, &actor, "manage_handbook")?;
        }
        ensure(self, project)?;
        let old = active(self, project)?;
        let mut data = payload(self, project, &old)?;
        let id = match field(&request, "op")? {
            "setup" => {
                data["kit"] = skills::ingest(
                    Path::new(field(&request, "kit")?),
                    Path::new(field(&request, "sdk_bin")?),
                )?;
                activate(self, project, Some(&old), &data, None)?
            }
            "source" => {
                let source = request
                    .get("policy")
                    .ok_or("Specify a policy or null to revoke it.")?;
                if !source.is_null() {
                    updates::validate_policy(source)?;
                }
                let policy = request["policy"]
                    .as_object()
                    .map(|_| request["policy"].to_string());
                self.docs
                    .lock()?
                    .execute(
                        "UPDATE amd_heads SET policy=?2,due=0 WHERE project=?1",
                        params![project, policy],
                    )
                    .map_err(db)?;
                old
            }
            "refresh" => refresh(self, project, request["approved_digest"].as_str())?,
            "rollback" => {
                let id = field(&request, "snapshot")?;
                payload(self, project, id)?;
                let n=self.docs.lock()?.execute("UPDATE amd_heads SET snapshot=?1,policy=NULL,due=NULL WHERE project=?2 AND snapshot=?3",
                    params![id,project,old]).map_err(db)?;
                if n != 1 {
                    return Err("Concurrent update; reload the handbook.".into());
                }
                id.to_string()
            }
            "history" => {
                let conn = self.docs.lock()?;
                let mut stmt = conn
                    .prepare("SELECT id FROM amd_snapshots WHERE project=?1 ORDER BY rowid DESC")
                    .map_err(db)?;
                let versions = stmt
                    .query_map([project], |r| r.get::<_, String>(0))
                    .map_err(db)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(db)?;
                return Ok(json!({"snapshot":old,"history":versions}));
            }
            _ => return Err("Expected setup, source, refresh, rollback or history.".into()),
        };
        Ok(json!({"snapshot":id}))
    }

    pub(crate) fn sweep_handbooks(&self) -> Result<(), String> {
        let due = {
            let conn = self.docs.lock()?;
            // No handbook was ever set up: write nothing and start nothing.
            if !conn.table_exists(None, "amd_heads").map_err(db)? {
                return Ok(());
            }
            let mut stmt=conn.prepare("UPDATE amd_heads SET due=unixepoch()+86400 WHERE policy IS NOT NULL AND due<=unixepoch() RETURNING project").map_err(db)?;
            let projects = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(db)?
                .collect::<Result<BTreeSet<_>, _>>()
                .map_err(db)?;
            projects
        };
        for project in due {
            if !enabled(self, &project)? {
                continue;
            }
            if refresh(self, &project, None).is_err() {
                eprintln!(
                    "Handbook refresh failed for {project}; the previous snapshot remains active."
                );
            }
        }
        Ok(())
    }
}

pub(crate) fn enabled(c: &Controller, project: &str) -> Result<bool, String> {
    let conn = c.board.conn_for_events().map_err(db)?;
    if !conn.table_exists(None, "experiment_projects").map_err(db)? {
        return Ok(false);
    }
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM experiment_projects WHERE project=?1 AND enabled=1)",
        [project],
        |r| r.get(0),
    )
    .map_err(db)
}

fn refresh(c: &Controller, project: &str, approval: Option<&str>) -> Result<String, String> {
    let prior = active(c, project)?;
    let policy: String = c
        .docs
        .lock()?
        .query_row(
            "SELECT policy FROM amd_heads WHERE project=?1",
            [project],
            |r| r.get(0),
        )
        .map_err(|_| "No approved handbook source.")?;
    let mut data = payload(c, project, &prior)?;
    let root = c.dir.join("experiments/updates").join(sha(project));
    data["update"] =
        updates::refresh(&root, &serde_json::from_str(&policy).map_err(db)?, approval)?;
    activate(c, project, Some(&prior), &data, Some(&policy))
}

pub(crate) fn agent_search(
    c: &Controller,
    ctx: &crate::tools::ToolContext<'_>,
    args: &Value,
) -> Result<crate::tools::ToolResult, crate::tools::ToolError> {
    use crate::tools::{ToolError, ToolResult};
    let project = ctx
        .services
        .project
        .as_deref()
        .ok_or_else(|| ToolError::EgressDenied(DENIED.into()))?;
    if !enabled(c, project).map_err(ToolError::Workspace)? {
        return Err(ToolError::EgressDenied(DENIED.into()));
    }
    let mut request = json!({"target":args["target"],"query":args["query"]});
    if let Some(id) = args.get("snapshot") {
        request["snapshot"] = id.clone();
    }
    let data = query(c, project, &request).map_err(ToolError::BadArguments)?;
    let secrets = ctx
        .services
        .secrets
        .as_ref()
        .and_then(|store| store.redaction_values().ok());
    let output = docs_cache::mask_secrets(&data.to_string(), secrets.as_deref());
    Ok(ToolResult {
        output,
        log_handle: None,
        revision: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sweep_without_a_handbook_writes_nothing_and_starts_nothing() {
        let c = Controller::open_fixture(&Controller::scratch("handbook-idle"), 1).unwrap();
        c.board.create_project("Plain").unwrap();
        c.sweep_handbooks().unwrap();
        let tables: i64 = c
            .docs
            .lock()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name LIKE 'amd\\_%' ESCAPE '\\'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 0);
    }

    #[test]
    fn a_bad_update_cannot_change_an_active_run_or_its_references() {
        let c = Controller::open_fixture(&Controller::scratch("handbook-rollback"), 1).unwrap();
        let p = c.board.create_project("Kernels").unwrap();
        let session = c
            .auth
            .setup_owner("owner", "fixture-pass")
            .unwrap()
            .unwrap();
        c.experiment(&session.token, &p.id, json!({"op":"enable","enabled":true}))
            .unwrap();
        let first = active(&c, &p.id).unwrap();
        let lookup = |id: &str| {
            query(
                &c,
                &p.id,
                &json!({"target":"gfx1151","query":"testwave","snapshot":id}),
            )
            .unwrap()
        };
        let valid = json!({"version":1,"update":{"documents":[{"target":"gfx1151","title":"Test",
            "kind":"procedure","source":"fixture","revision":"1","body":"testwave"}]}});
        assert!(activate(&c, &p.id, Some(&first), &valid, Some("revoked")).is_err());
        let current = activate(&c, &p.id, Some(&first), &valid, None).unwrap();
        assert_ne!(first, current);
        let before = lookup(&current);
        assert_eq!(before["hits"].as_array().unwrap().len(), 1);
        let invalid = json!({"version":1,"update":{"documents":[{"title":"No reference"}]}});
        assert!(activate(&c, &p.id, Some(&current), &invalid, None).is_err());
        assert_eq!(active(&c, &p.id).unwrap(), current);
        assert_eq!(lookup(&current), before);
        assert_eq!(lookup(&first)["hits"], json!([]));
        c.manage_handbook(
            &session.token,
            &p.id,
            json!({"op":"rollback","snapshot":first}),
        )
        .unwrap();
        assert_eq!(active(&c, &p.id).unwrap(), first);
        assert_eq!(lookup(&current), before);
        assert!(activate(&c, &p.id, Some(&current), &valid, None).is_err());
    }
}
