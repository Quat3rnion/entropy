//! Opt-in experiments share the card database and the signed-in controller
//! identity. A draft edit appends a snapshot; it cannot modify past evidence.
use crate::{
    auth::{Principal, Role},
    controller::Controller,
};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

mod agents;
/// Test seams around experiment Git calls, for this thread only.
#[cfg(test)]
pub(crate) mod hooks {
    use std::cell::RefCell;
    type Each = RefCell<Option<Box<dyn Fn()>>>;
    type Once = RefCell<Option<Box<dyn FnOnce()>>>;
    thread_local! {
        /// Runs before every Git command of an experiment operation.
        pub(crate) static ON_GIT: Each = const { RefCell::new(None) };
        /// Runs once, after the Git work and before the board transaction.
        pub(crate) static AFTER_GIT: Once = const { RefCell::new(None) };
    }
    pub(super) fn on_git() {
        ON_GIT.with(|hook| {
            if let Some(hook) = hook.borrow().as_ref() {
                hook();
            }
        });
    }
}
mod analysis;
#[cfg(target_os = "linux")]
mod bridges;
#[cfg(target_os = "linux")]
mod broker;
mod credentials;
pub mod evidence;
#[cfg(target_os = "linux")]
pub mod fleet;
#[cfg(target_os = "linux")]
mod grants;
pub mod handbook;
#[cfg(target_os = "linux")]
mod host_shell;
#[cfg(target_os = "linux")]
mod hosted;
mod private;
pub(crate) mod process;
#[cfg(target_os = "linux")]
mod review;
mod runs;
mod selection;
#[cfg(target_os = "linux")]
mod shell;

#[derive(Serialize, Deserialize, Default)]
struct Experiment {
    hypothesis: String,
    variants: BTreeMap<String, Variant>,
    imports: Vec<String>,
    comments: Vec<Value>,
    contract: Option<runs::Contract>,
    #[serde(default)]
    worker_pin: Option<String>,
    #[serde(default)]
    policy_pin: Option<String>,
    #[serde(default)]
    refresh_branch: Option<String>,
    #[serde(default)]
    refreshed: bool,
    #[serde(default)]
    decision: Option<Value>,
}

#[derive(Serialize, Deserialize)]
struct Variant {
    author: String,
    snapshots: Vec<Snapshot>,
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    revision: String,
    patch: String,
}

/// Add one revision of a variant.
fn add_revision(variant: &mut Variant, revision: String, patch: String) -> Result<(), String> {
    if variant.snapshots.len() >= SNAPSHOTS_MAX {
        return Err("This variant has the most revisions it can hold.".into());
    }
    variant.snapshots.push(Snapshot { revision, patch });
    Ok(())
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value[key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
        .ok_or_else(|| format!("Missing or invalid {key}."))
}

fn db(error: impl std::fmt::Display) -> String {
    format!("Experiment storage: {error}")
}

fn schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS experiment_projects(
            project TEXT PRIMARY KEY, enabled INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS experiment_members(
            project TEXT NOT NULL, principal TEXT NOT NULL, role TEXT NOT NULL,
            PRIMARY KEY(project,principal));
        CREATE TABLE IF NOT EXISTS experiments(card TEXT PRIMARY KEY, payload TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS experiment_audit(
            seq INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT NOT NULL,
            subject TEXT NOT NULL, actor TEXT NOT NULL, action TEXT NOT NULL, detail TEXT NOT NULL);
    ",
    )
    .map_err(db)?;
    #[cfg(target_os = "linux")]
    grants::schema(conn)?;
    runs::schema(conn)
}

fn audit(
    conn: &Connection,
    card: &str,
    actor: &Principal,
    action: &str,
    detail: Value,
) -> Result<(), String> {
    let kind = format!("experiment.{action}");
    let at = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO experiment_audit(at,subject,actor,action,detail) VALUES (?1,?2,?3,?4,?5)",
        params![at, card, actor.id, action, detail.to_string()],
    )
    .map_err(db)?;
    // Board events can be read outside the experiment membership boundary.
    conn.execute(
        "INSERT INTO events(at,card_id,kind,detail) VALUES (?1,?2,?3,'{}')",
        params![at, card, kind],
    )
    .map_err(db)?;
    Ok(())
}

/// Limits on the experiment record: one JSON value that each change rewrites.
/// The patch limit is the agent's own.
const TEXT_MAX: usize = 4 * 1024;
pub(crate) const PATCH_MAX: usize = 256 * 1024;
const COMMENTS_MAX: usize = 200;
const VARIANTS_MAX: usize = 16;
const SNAPSHOTS_MAX: usize = 32;
const RECORD_MAX: usize = 4 * 1024 * 1024;
/// Comments and variants stop here, so that the owner's operations still fit.
const SHARED_MAX: usize = 3 * 1024 * 1024;

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    let text = field(value, key)?;
    if text.len() > TEXT_MAX {
        return Err(format!("The {key} is longer than 4 KiB."));
    }
    Ok(text)
}

const DENIED: &str = "Forbidden: insufficient experiment access.";

fn authorize(
    conn: &Connection,
    project: &str,
    actor: &Principal,
    operation: &str,
) -> Result<(), String> {
    let enabled = conn
        .query_row(
            "SELECT enabled FROM experiment_projects WHERE project=?1",
            [project],
            |r| r.get::<_, bool>(0),
        )
        .optional()
        .map_err(db)?
        .unwrap_or(false);
    if operation != "enable" && !enabled {
        let known = actor.role == Role::Owner
            || conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM experiment_members WHERE project=?1 AND principal=?2)",
                    params![project, actor.id],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(db)?;
        return Err(if known {
            "Experiments are disabled.".into()
        } else {
            DENIED.into()
        });
    }
    if actor.role == Role::Owner {
        return Ok(());
    }
    let grant = conn
        .query_row(
            "SELECT role FROM experiment_members WHERE project=?1 AND principal=?2",
            params![project, actor.id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(db)?;
    let allowed = match operation {
        "inspect" | "replay" | "artifact" | "handbook" | "check_command" | "analysis"
        | "preview" => grant.is_some(),
        "create"
        | "comment"
        | "variant"
        | "run"
        | "cancel"
        | "personal_credential"
        | "providers_view"
        | "agent_start"
        | "agent_cancel" => {
            actor.role >= Role::Operator
                && matches!(grant.as_deref(), Some("contributor" | "owner"))
        }
        "enable" => false,
        _ => actor.role >= Role::Admin && grant.as_deref() == Some("owner"),
    };
    if allowed {
        Ok(())
    } else {
        Err(DENIED.into())
    }
}

/// False also for a board that never had an experiment.
pub(crate) fn project_enabled(conn: &Connection, project: &str) -> Result<bool, String> {
    if !conn.table_exists(None, "experiment_projects").map_err(db)? {
        return Ok(false);
    }
    Ok(conn
        .query_row(
            "SELECT enabled FROM experiment_projects WHERE project=?1",
            [project],
            |r| r.get(0),
        )
        .optional()
        .map_err(db)?
        .unwrap_or(false))
}

fn read(conn: &Connection, project: &str, card: &str) -> Result<Option<Experiment>, String> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT e.payload FROM cards c LEFT JOIN experiments e ON e.card=c.id
        WHERE c.project_id=?1 AND c.id=?2",
            params![project, card],
            |r| r.get(0),
        )
        .map_err(|_| "Card not found in project.")?;
    raw.map(|s| serde_json::from_str(&s).map_err(db))
        .transpose()
}

/// Save after a change that a contributor or an agent makes.
fn save_shared(conn: &Connection, card: &str, experiment: &Experiment) -> Result<(), String> {
    if serde_json::to_string(experiment).map_err(db)?.len() > SHARED_MAX {
        return Err("The experiment record is full for comments and variants (3 MiB).".into());
    }
    save(conn, card, experiment)
}

fn save(conn: &Connection, card: &str, experiment: &Experiment) -> Result<(), String> {
    let payload = serde_json::to_string(experiment).map_err(db)?;
    if payload.len() > RECORD_MAX {
        return Err("The experiment record is full (4 MiB).".into());
    }
    conn.execute(
        "INSERT INTO experiments(card,payload) VALUES (?1,?2)
        ON CONFLICT(card) DO UPDATE SET payload=excluded.payload",
        params![card, payload],
    )
    .map_err(db)?;
    Ok(())
}

impl Controller {
    #[cfg(not(target_os = "linux"))]
    pub fn experiment_fleet(&self, _: &str, _: Value) -> Result<Value, String> {
        Err("Live experiment workers require a Linux controller.".into())
    }

    /// This entry point is local-only. Fleet configuration can contain host
    /// paths and credentials; the experiment HTTP endpoint never accepts it.
    #[cfg(target_os = "linux")]
    pub fn experiment_fleet(&self, token: &str, request: Value) -> Result<Value, String> {
        let actor = self.auth.require(token, Role::Owner)?;
        let op = field(&request, "op")?;
        let project = if op == "register" {
            let project = field(&request, "project")?;
            self.board.project(project).map_err(db)?;
            if let Some(host) = request["worker"]["host"].as_str() {
                if crate::hosts::get(self, host)?["project_id"] != project {
                    return Err(DENIED.into());
                }
            }
            project
        } else {
            ""
        };
        let mut conn = self.board.conn_for_events().map_err(db)?;
        schema(&conn)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let target = match op {
            "list" => return fleet::list_workers(self),
            "register" => field(&request["worker"], "id")?,
            "remove" => field(&request, "id")?,
            "configure" => "*",
            _ => return Err("Expected list, register, remove or configure.".into()),
        };
        let busy:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM experiment_attempts WHERE result IS NULL AND (worker=?1 OR ?1='*')
            UNION ALL SELECT 1 FROM experiment_agents WHERE state IN ('running','unknown') AND (worker=?1 OR ?1='*'))",[target],|r|r.get(0)).map_err(db)?;
        if busy {
            return Err("Reconcile outstanding work before changing the fleet.".into());
        }
        // A new registration invalidates every prior approval for this id,
        // even when the worker name stays the same.
        match op {
            "register" => tx.execute("INSERT INTO experiment_workers(worker,project,registration) VALUES(?1,?2,?3)
                ON CONFLICT(worker) DO UPDATE SET project=excluded.project,registration=excluded.registration",
                params![target,project,uuid::Uuid::new_v4().to_string()]),
            "remove" => tx.execute("DELETE FROM experiment_workers WHERE worker=?1",[target]),
            "configure" => tx.execute("UPDATE experiment_workers SET registration=?1",[uuid::Uuid::new_v4().to_string()]),
            _=>unreachable!(),
        }.map_err(db)?;
        let result = match op {
            "register" => fleet::register_worker(self, &request["worker"]),
            "remove" => fleet::remove_worker(self, target),
            "configure" => fleet::configure(self, &request["settings"]),
            _ => unreachable!(),
        }?;
        let mut detail = json!({"worker":target});
        if request["worker"]["unconfined_local"] == true {
            detail["unconfined_local"] = json!(true);
        }
        audit(&tx, "fleet", &actor, op, detail)?;
        tx.commit().map_err(db)?;
        Ok(result)
    }

    /// Outbound support is off until the host operator enrolls a worker. A
    /// listener that cannot start is reported; the controller starts anyway.
    #[cfg(target_os = "linux")]
    pub fn start_experiment_listener(&self) -> Result<(), String> {
        let started =
            fleet::registry::load(&self.dir.join("experiments/fleet")).and_then(|workers| {
                if workers
                    .values()
                    .any(|w| w.kind == fleet::registry::WorkerKind::Outbound)
                {
                    fleet::serve_inbound(self)?;
                }
                Ok(())
            });
        if let Err(err) = started {
            let text = crate::traces::TraceStore::redact(&format!(
                "The experiment worker listener did not start, so outbound workers cannot run. \
                 Correct the fault and restart the controller. {err}"
            ));
            eprintln!("{text}");
            if let Err(err) = self.notifications.append(
                crate::notifications::NotificationKind::Warning,
                "Experiment workers unavailable",
                &text,
                None,
                None,
            ) {
                eprintln!("Could not record the notification: {err}");
            }
        }
        Ok(())
    }

    /// Git for the operations that depend on it. Call without the board lock.
    #[cfg(target_os = "linux")]
    fn operation_git(
        &self,
        project: &str,
        actor: &Principal,
        op: &str,
        request: &Value,
    ) -> Result<Option<GitFacts>, String> {
        if !matches!(op, "approve" | "preview" | "finish" | "refresh") {
            return Ok(None);
        }
        let read = {
            let conn = self.board.conn_for_events().map_err(db)?;
            schema(&conn)?;
            authorize(&conn, project, actor, op)?;
            let card = field(request, "card")?;
            let candidate = if op == "preview" {
                crate::board::review::experiment_candidate(&conn, card).map_err(db)?
            } else {
                None
            };
            let revision = candidate.as_ref().map(|(revision, _)| revision.as_str());
            seen(&conn, project, card, revision)?
        };
        Ok(read.map(|seen| read_git(seen, op == "refresh")))
    }

    fn artifact_root(&self) -> PathBuf {
        self.dir.join("experiments/artifacts")
    }

    /// Only local operators may supply a filesystem path. HTTP clients can
    /// request replay by a digest already associated with their card.
    pub fn import_experiment(
        &self,
        token: &str,
        project: &str,
        card: &str,
        bundle: &Path,
    ) -> Result<Value, String> {
        let actor = self.auth.require(token, Role::Admin)?;
        {
            let conn = self.board.conn_for_events().map_err(db)?;
            schema(&conn)?;
            authorize(&conn, project, &actor, "import")?;
            read(&conn, project, card)?.ok_or("Create the hypothesis first.")?;
        }
        let report = evidence::import(&self.artifact_root(), bundle)?;
        let id = field(&report, "id")?;
        self.auth.require(token, Role::Admin)?;
        let mut conn = self.board.conn_for_events().map_err(db)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        authorize(&tx, project, &actor, "import")?;
        let mut exp = read(&tx, project, card)?.ok_or("Missing hypothesis.")?;
        if !exp.imports.iter().any(|s| s == id) {
            exp.imports.push(id.to_string());
            save(&tx, card, &exp)?;
            audit(
                &tx,
                card,
                &actor,
                "import",
                json!({"id":id,"replay_only":true}),
            )?;
        }
        tx.commit().map_err(db)?;
        Ok(report)
    }

    pub fn experiment(&self, token: &str, project: &str, request: Value) -> Result<Value, String> {
        let actor = self.auth.require(token, Role::Viewer).map_err(|_| DENIED)?;
        let op = field(&request, "op")?;
        // Foreground push reads the board with auth held. Never acquire
        // the auth mutex from inside the board transaction.
        let grant_target_exists = if op == "grant" {
            let target = field(&request, "principal")?;
            self.auth.principals()?.iter().any(|p| p.id == target)
        } else {
            false
        };
        self.board.project(project).map_err(db)?;
        #[cfg(target_os = "linux")]
        let git = self.operation_git(project, &actor, op, &request)?;
        let mut conn = self.board.conn_for_events().map_err(db)?;
        if op == "status" {
            let owner = actor.role == Role::Owner;
            let enabled = conn.table_exists(None, "experiment_projects").map_err(db)?
                && authorize(&conn, project, &actor, "inspect").is_ok();
            let role = if !enabled {
                None
            } else if owner {
                Some("owner".to_string())
            } else {
                conn.query_row(
                    "SELECT role FROM experiment_members WHERE project=?1 AND principal=?2",
                    params![project, actor.id],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(db)?
            };
            return Ok(json!({"enabled":enabled,"role":role,"can_enable":owner,
                "can_edit":enabled && authorize(&conn,project,&actor,"variant").is_ok(),
                "can_approve":enabled && authorize(&conn,project,&actor,"approve").is_ok()}));
        }
        schema(&conn)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let permission = if op == "credential" && request["scope"] == "personal" {
            "personal_credential"
        } else {
            op
        };
        authorize(&tx, project, &actor, permission)?;
        if op == "analysis" {
            let source = analysis::lookup(
                &tx,
                project,
                field(&request, "card")?,
                field(&request, "id")?,
            )?;
            tx.commit().map_err(db)?;
            drop(conn);
            let data = analysis::render(self, source)?;
            // Replaying a whole archive can outlast a grant or session.
            let current = self.auth.session(token)?.ok_or(DENIED)?;
            if current.id != actor.id {
                return Err(DENIED.into());
            }
            let conn = self.board.conn_for_events().map_err(db)?;
            authorize(&conn, project, &current, "analysis")?;
            return Ok(data);
        }
        #[cfg(target_os = "linux")]
        if matches!(op, "host_policy" | "host_grant" | "host_revoke") {
            let response = grants::manage(self, &tx, project, &actor, &request)?;
            if op == "host_grant" {
                agents::validate_host(self, &tx, project, &response)?;
            }
            audit(&tx, project, &actor, op, response.clone())?;
            tx.commit().map_err(db)?;
            return Ok(response);
        }
        if matches!(op, "providers" | "credential" | "providers_view") {
            credentials::schema(&tx)?;
            let response = credentials::configure(self, &tx, project, &actor, &request)?;
            if op == "providers" {
                tx.execute("UPDATE experiment_agents SET cancel=1,
                    state=CASE WHEN state='approved' THEN 'cancelled' ELSE state END
                    WHERE state IN ('approved','running') AND card IN (SELECT id FROM cards WHERE project_id=?1)
                    AND json_extract(spec,'$.limits.provider') NOT IN (SELECT value FROM json_each(?2))",
                    params![project,response["allowed"].to_string()]).map_err(db)?;
            }
            if op == "credential" && request["purpose"] == "bridge" {
                // Invalidate the old approval in the same transaction as the
                // key change. A personal rotation never affects a teammate.
                tx.execute(
                    "UPDATE experiment_agents SET cancel=1,
                     state=CASE WHEN state='approved' THEN 'cancelled' ELSE state END
                     WHERE card IN (SELECT id FROM cards WHERE project_id=?1)
                     AND state IN ('approved','running')
                     AND json_extract(spec,'$.limits.provider')=?2
                     AND json_extract(spec,'$.limits.scope')=?3
                     AND json_type(spec,'$.limits.bridge.account')='text'
                     AND (?3='project' OR actor=?4)",
                    params![
                        project,
                        field(&request, "provider")?,
                        field(&request, "scope")?,
                        actor.id
                    ],
                )
                .map_err(db)?;
            }
            if op != "providers_view" {
                // Never retain the submitted credential in event or audit data.
                audit(
                    &tx,
                    project,
                    &actor,
                    op,
                    json!({
                        "personal": permission == "personal_credential",
                        "bridge": op == "credential" && request["purpose"]=="bridge",
                        "removed": op == "credential" && request["value"].is_null()
                    }),
                )?;
            }
            tx.commit().map_err(db)?;
            return Ok(response);
        }
        if matches!(op, "handbook" | "check_command") {
            tx.commit().map_err(db)?;
            drop(conn);
            return handbook::query(self, project, &request);
        }
        if op == "enable" {
            let enabled = request["enabled"].as_bool().ok_or("Expected enabled.")?;
            if !enabled {
                let busy:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM experiment_attempts a JOIN cards c ON c.id=a.card WHERE c.project_id=?1 AND a.result IS NULL
                    UNION ALL SELECT 1 FROM experiment_agents a JOIN cards c ON c.id=a.card WHERE c.project_id=?1 AND a.state IN ('running','unknown'))", [project], |row| row.get(0)).map_err(db)?;
                if busy {
                    return Err("Reconcile outstanding work before disabling experiments.".into());
                }
            }
            if enabled {
                handbook::ensure(self, project)?;
            }
            tx.execute(
                "INSERT INTO experiment_projects VALUES(?1,?2) ON CONFLICT(project)
                DO UPDATE SET enabled=excluded.enabled",
                params![project, enabled],
            )
            .map_err(db)?;
            audit(&tx, project, &actor, op, json!({"enabled":enabled}))?;
            tx.commit().map_err(db)?;
            return Ok(json!({"enabled":enabled}));
        }
        if op == "grant" {
            let principal = field(&request, "principal")?;
            let role = field(&request, "role")?;
            if actor.role != Role::Owner {
                let target_owner:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM experiment_members WHERE project=?1 AND principal=?2 AND role='owner')",params![project,principal],|r|r.get(0)).map_err(db)?;
                if role == "owner" || target_owner {
                    return Err(DENIED.into());
                }
            }
            if !grant_target_exists && role != "revoke" {
                return Err("Unknown principal.".into());
            }
            match role {
                "owner" | "contributor" | "viewer" => tx.execute(
                    "INSERT INTO experiment_members VALUES(?1,?2,?3)
                    ON CONFLICT(project,principal) DO UPDATE SET role=excluded.role",
                    params![project, principal, role],
                ),
                "revoke" => tx.execute(
                    "DELETE FROM experiment_members WHERE project=?1 AND principal=?2",
                    params![project, principal],
                ),
                _ => return Err("Unknown project role.".into()),
            }
            .map_err(db)?;
            audit(
                &tx,
                project,
                &actor,
                op,
                json!({"principal":principal,"role":role}),
            )?;
            tx.commit().map_err(db)?;
            return Ok(json!({"principal":principal,"role":role}));
        }
        let card = field(&request, "card")?;
        let existing = read(&tx, project, card)?;
        if op == "detach" {
            let exp = existing.ok_or("Missing hypothesis.")?;
            if exp
                .decision
                .as_ref()
                .is_some_and(|d| d["outcome"] == "winner")
            {
                return Err("An experiment with a winner cannot be detached.".into());
            }
            let busy: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM experiment_attempts WHERE card=?1 AND result IS NULL
                        UNION ALL SELECT 1 FROM experiment_agents WHERE card=?1
                        AND state IN ('running','unknown'))",
                    [card],
                    |r| r.get(0),
                )
                .map_err(db)?;
            if busy {
                return Err("Reconcile outstanding work before detaching.".into());
            }
            tx.execute(
                "UPDATE experiment_agents SET state='cancelled',cancel=1
                    WHERE card=?1 AND state='approved'",
                [card],
            )
            .map_err(db)?;
            tx.execute("DELETE FROM experiments WHERE card=?1", [card])
                .map_err(db)?;
            // The audit keeps what was removed. Runs stay in their own table.
            let detail = json!({"hypothesis":exp.hypothesis});
            audit(&tx, card, &actor, op, detail)?;
            tx.commit().map_err(db)?;
            return Ok(json!({"card":card,"detached":true}));
        }
        let mut exp = if op == "create" {
            if existing.is_some() {
                return Err("Card already has a hypothesis.".into());
            }
            let late: bool = tx
                .query_row(
                    "SELECT status IN ('review','done','canceled','archived')
                        OR EXISTS(SELECT 1 FROM card_publications WHERE card=?1)
                        FROM cards WHERE id=?1 AND project_id=?2",
                    params![card, project],
                    |r| r.get(0),
                )
                .map_err(db)?;
            if late {
                return Err("This card is in review, published or closed.".into());
            }
            Experiment {
                hypothesis: text(&request, "hypothesis")?.into(),
                ..Default::default()
            }
        } else {
            existing.ok_or("Missing hypothesis.")?
        };
        if exp.decision.is_some()
            && !(op == "refresh"
                && exp
                    .decision
                    .as_ref()
                    .is_some_and(|d| d["outcome"] == "winner"))
            && matches!(
                op,
                "variant"
                    | "approve"
                    | "run"
                    | "negative"
                    | "agent_approve"
                    | "agent_start"
                    | "finish"
                    | "refresh"
            )
        {
            return Err("This experiment has a terminal decision.".into());
        }
        if matches!(
            op,
            "approve" | "negative" | "variant" | "finish" | "refresh"
        ) {
            let variant = if op == "variant" {
                Some(field(&request, "name")?)
            } else {
                None
            };
            let busy: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM experiment_agents WHERE card=?1
                AND (?2 IS NULL OR variant=?2) AND state IN ('running','unknown'))",
                    params![card, variant],
                    |r| r.get(0),
                )
                .map_err(db)?;
            if busy {
                return Err("Reconcile the active agent first.".into());
            }
            tx.execute("UPDATE experiment_agents SET state='cancelled',cancel=1 WHERE card=?1 AND (?2 IS NULL OR variant=?2) AND state='approved'",params![card,variant]).map_err(db)?;
        }
        let detail = match op {
            #[cfg(target_os = "linux")]
            "agent_start" => {
                let task = agents::admit(self, &tx, &actor, project, &exp, &request)?;
                tx.commit().map_err(db)?;
                drop(conn);
                return agents::execute(self, token, &actor, &exp, task);
            }
            #[cfg(target_os = "linux")]
            "agent_approve" => agents::approve(self, &tx, project, &exp, &request)?,
            "agent_cancel" => agents::cancel(&tx, card, &actor, field(&request, "id")?)?,
            "agent_reconcile" => agents::reconcile(&tx, card, &actor, &request)?,
            "create" => json!({"hypothesis":exp.hypothesis}),
            "inspect" => {
                let attempts = runs::list(&tx, card)?;
                let selection = if exp.contract.is_some() {
                    selection::rank(&exp, &attempts)?
                } else {
                    json!({"winner":null,"contenders":[],"pending":[]})
                };
                return Ok(
                    json!({"card":card,"experiment":exp,"attempts":attempts,"selection":selection,"agents":agents::list(&tx,card)?,
                    "speedup":exp.decision.as_ref().map_or(json!("not_run"),|d|d["speedup"].clone())}),
                );
            }
            #[cfg(target_os = "linux")]
            "preview" | "finish" | "refresh" => {
                let scope = review::Scope::load(&tx, project)?;
                let attempts = runs::list(&tx, card)?;
                if op == "refresh" {
                    let blocked: bool = tx
                        .query_row(
                            "SELECT status IN ('running','done','canceled','archived')
                        OR EXISTS(SELECT 1 FROM card_publications WHERE card=?1)
                        FROM cards WHERE id=?1",
                            [card],
                            |r| r.get(0),
                        )
                        .map_err(db)?;
                    if blocked {
                        return Err(
                            "Cannot refresh a running, closed or publication-bound card.".into(),
                        );
                    }
                    let git = current(git.as_ref(), &tx, project, card, None)?;
                    let mut detail = scope.refresh(self, &tx, project, &mut exp, &attempts, git)?;
                    // The previous decision remains in audit history only. Never
                    // transfer its qualification to a new baseline.
                    detail["previous_decision"] = json!(exp.decision.take());
                    detail
                } else {
                    let candidate = if op == "preview" {
                        crate::board::review::experiment_candidate(&tx, card).map_err(db)?
                    } else {
                        None
                    };
                    let revision = candidate.as_ref().map(|(revision, _)| revision.as_str());
                    let git = current(git.as_ref(), &tx, project, card, revision)?;
                    let mut preview =
                        scope.preview(&self.dir, &tx, project, &exp, &attempts, Some(&git.head))?;
                    if op == "preview" {
                        if exp.decision.is_some() && preview["eligible"] == true {
                            if let Some((revision, checks)) = candidate {
                                match publication_binding(
                                    &tx,
                                    project,
                                    card,
                                    &revision,
                                    &checks,
                                    Some(git),
                                    true,
                                ) {
                                    Ok(Some(_)) => {
                                        preview["verified_candidate"] = json!(revision);
                                        preview["policy"]["checks"] = json!({"regression":checks["regression"],"base":checks["base"]});
                                    }
                                    Err(reason) => {
                                        preview["eligible"] = json!(false);
                                        preview["reason"] = json!(reason);
                                    }
                                    Ok(None) => return Err(DENIED.into()),
                                }
                            }
                        }
                        return Ok(preview);
                    }
                    if preview["eligible"] != true
                        || field(&request, "preview")? != field(&preview, "pin")?
                    {
                        return Err("Review the current eligible winner before finishing.".into());
                    }
                    let decision = json!({"outcome":"winner","actor":actor.id,"speedup":"passed",
                        "winner":preview["winner"],"destination":preview["destination"],"policy":preview["policy"],
                        "preview":preview["pin"],"publication_checks":"not_run"});
                    exp.decision = Some(decision.clone());
                    decision
                }
            }
            #[cfg(not(target_os = "linux"))]
            "artifact" | "approve" | "run" | "recover" | "cancel" | "attempt_reconcile" => {
                return Err("Live experiments require a Linux controller.".into())
            }
            #[cfg(target_os = "linux")]
            "artifact" => {
                let id = field(&request, "id")?;
                let name = field(&request, "name")?;
                let offset = match request.get("offset") {
                    Some(v) => v.as_u64().ok_or("Invalid artifact offset.")?,
                    None => 0,
                };
                // Look up the committed descriptor by card and attempt. Neither
                // the caller's name nor an unverified digest is a file path.
                let result:String=tx.query_row("SELECT result FROM experiment_attempts WHERE id=?1 AND card=?2 AND result IS NOT NULL",
                    params![id,card],|r|r.get(0)).map_err(|_|"Attempt evidence not found.")?;
                let result: Value = serde_json::from_str(&result).map_err(db)?;
                let entry = result["artifacts"]
                    .as_array()
                    .and_then(|a| a.iter().find(|v| v["name"] == name))
                    .ok_or("Artifact not found.")?;
                let digest = field(entry, "sha256")?;
                if digest.len() != 64
                    || !digest.bytes().all(|ch| ch.is_ascii_hexdigit())
                    || uuid::Uuid::parse_str(id).is_err()
                {
                    return Err("Invalid artifact descriptor.".into());
                }
                tx.commit().map_err(db)?;
                drop(conn);
                let blob = fleet::artifacts::Store::open(&self.dir).load_blob(id, digest)?;
                if entry["bytes"] != blob.len() || fleet::artifacts::sha256_hex(&blob) != digest {
                    return Err("Artifact failed integrity check.".into());
                }
                let start = usize::try_from(offset).map_err(|_| "Invalid artifact offset.")?;
                let chunk = blob.get(start..).ok_or("Offset past end of artifact.")?;
                let data = fleet::artifacts::encode_chunk(&chunk[..chunk.len().min(256 * 1024)]);
                return Ok(json!({"offset":offset,"bytes":blob.len(),"sha256":digest,"data":data}));
            }
            "negative" => {
                // This is a research outcome, never a passed speedup check.
                // Board completion still uses the project's completion contract.
                let attempts = runs::list(&tx, card)?;
                let contract =
                    serde_json::to_value(exp.contract.as_ref().ok_or("Missing approval.")?)
                        .map_err(db)?;
                let current: Vec<_> = attempts
                    .iter()
                    .filter(|r| {
                        // An attempt that the owner closed measured nothing.
                        if r["result"]["reconciled"] == true
                            || r["policy_pin"].as_str() != exp.policy_pin.as_deref()
                        {
                            return false;
                        }
                        let mut approved = r["contract"].clone();
                        if let Some(obj) = approved.as_object_mut() {
                            obj.remove("handbook");
                            if obj
                                .remove("worker_pin")
                                .and_then(|v| v.as_str().map(str::to_string))
                                != exp.worker_pin
                            {
                                return false;
                            }
                            if obj.remove("agent_task").is_some() {
                                if let Some(deadline) = obj.remove("approved_deadline") {
                                    obj.insert("deadline".into(), deadline);
                                }
                            }
                        }
                        approved == contract
                    })
                    .collect();
                let measured_all = exp.variants.iter().all(|(name, variant)| {
                    variant.snapshots.last().is_some_and(|snapshot| {
                        current
                            .iter()
                            .any(|r| r["variant"] == *name && r["revision"] == snapshot.revision)
                    })
                });
                if current.is_empty()
                    || !measured_all
                    || current.iter().any(|r| {
                        r["state"] != "completed"
                            || r["result"]["valid"] != true
                            || r["result"]["session_pass"] != false
                    })
                {
                    return Err(
                        "A negative result requires complete, valid measurements and no winner."
                            .into(),
                    );
                }
                let decision = json!({"outcome":"no_improvement","speedup":"failed","actor":actor.id,
                    "summary":text(&request,"summary")?,"attempts":current.iter().map(|r|&r["id"]).collect::<Vec<_>>()});
                exp.decision = Some(decision.clone());
                decision
            }
            "comment" => {
                if exp.comments.len() >= COMMENTS_MAX {
                    return Err("This experiment has the most comments it can hold.".into());
                }
                let entry = json!({"actor":actor.id,"text":text(&request,"text")?,"at":Utc::now()});
                exp.comments.push(entry.clone());
                entry
            }
            "variant" => {
                let name = field(&request, "name")?;
                if name.len() > 64
                    || matches!(name, "." | "..")
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                {
                    return Err(
                        "A variant name has at most 64 letters, digits, '.', '_' or '-'.".into(),
                    );
                }
                let patch = field(&request, "patch")?;
                if patch.len() > PATCH_MAX {
                    return Err("The patch is larger than 256 KiB.".into());
                }
                let approved = match &exp.contract {
                    Some(contract) => Some(contract.edit_paths.as_slice()),
                    None => None,
                };
                check_patch(patch, approved)?;
                if !exp.variants.contains_key(name) && exp.variants.len() >= VARIANTS_MAX {
                    return Err("This experiment has the most variants it can hold.".into());
                }
                let v = exp.variants.entry(name.into()).or_insert_with(|| Variant {
                    author: actor.id.clone(),
                    snapshots: vec![],
                });
                if v.author != actor.id {
                    return Err(DENIED.into());
                }
                if v.snapshots.last().map(|s| s.revision.as_str()) != request["parent"].as_str() {
                    return Err("Stale variant.".into());
                }
                let revision: String = Sha256::digest(patch.as_bytes())
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                add_revision(v, revision.clone(), patch.into())?;
                json!({"name":name,"revision":revision})
            }
            "replay" | "archive" => {
                let id = field(&request, "id")?;
                if !exp.imports.iter().any(|s| s == id) {
                    return Err(DENIED.into());
                }
                if op == "archive" {
                    evidence::archive(&self.artifact_root(), id)?;
                    audit(&tx, card, &actor, op, json!({"id":id}))?;
                }
                tx.commit().map_err(db)?;
                drop(conn);
                return evidence::replay(&self.artifact_root(), id);
            }
            #[cfg(target_os = "linux")]
            "approve" => {
                let contract = runs::approve(&tx, card, &request["contract"])?;
                exp.worker_pin = Some(runs::worker_pin(self, &tx, project, &contract)?);
                let scope = review::Scope::load(&tx, project)?;
                let git = current(git.as_ref(), &tx, project, card, None)?;
                exp.refresh_branch = scope.approved_branch(&request, &git.head)?;
                exp.policy_pin = Some(scope.pin);
                let mut detail = serde_json::to_value(&contract).map_err(db)?;
                detail["refresh_branch"] = json!(exp.refresh_branch);
                detail["policy_pin"] = json!(exp.policy_pin);
                exp.contract = Some(contract);
                detail
            }
            #[cfg(target_os = "linux")]
            "run" | "recover" => {
                let job = runs::reserve(self, &tx, &actor, project, &exp, &request)?;
                tx.commit().map_err(db)?;
                drop(conn);
                return runs::execute(self, &actor, job, op == "recover");
            }
            #[cfg(target_os = "linux")]
            "cancel" => runs::cancel(self, &tx, card, field(&request, "id")?, &actor)?,
            #[cfg(target_os = "linux")]
            "attempt_reconcile" => runs::reconcile(self, &tx, card, &actor, &request)?,
            _ => return Err("Unknown experiment operation.".into()),
        };
        if matches!(op, "comment" | "variant") {
            save_shared(&tx, card, &exp)?;
        } else {
            save(&tx, card, &exp)?;
        }
        audit(&tx, card, &actor, op, detail.clone())?;
        tx.commit().map_err(db)?;
        Ok(detail)
    }
}

/// The answer when the board no longer holds what Git was asked about.
pub(crate) const CHANGED: &str = "The experiment or its project changed while Git ran. Try again.";

/// Everything in the board that an experiment Git result depends on.
#[derive(PartialEq)]
struct Seen {
    /// Project settings, directory, remote, target branch and destination.
    scope: String,
    directory: Option<String>,
    branch: Option<String>,
    /// Variants and their revisions, contract and decision.
    experiment: String,
    attempts: Vec<Value>,
    candidate: Option<String>,
}

/// Git results for one experiment. They are read without the board lock, and
/// count only while the board still holds what [`Seen`] records. The target
/// head lives in Git only: the board lock never stopped it from moving.
pub(crate) struct GitFacts {
    seen: Seen,
    head: Result<String, String>,
    /// Whether the candidate is exactly the winner's patch on the baseline.
    tree: Result<(), String>,
    refreshed: Result<Value, String>,
}

#[cfg(target_os = "linux")]
use agents::workspace::check_patch;

/// Variants are applied and measured on a Linux controller only.
#[cfg(not(target_os = "linux"))]
fn check_patch(_patch: &str, _approved: Option<&[String]>) -> Result<(), String> {
    Err("Experiment variants need a Linux controller.".into())
}

#[cfg(target_os = "linux")]
fn seen(
    conn: &Connection,
    project: &str,
    card: &str,
    candidate: Option<&str>,
) -> Result<Option<Seen>, String> {
    if !conn.table_exists(None, "experiments").map_err(db)? {
        return Ok(None);
    }
    let Some(exp) = read(conn, project, card)? else {
        return Ok(None);
    };
    let scope = review::Scope::load(conn, project)?;
    Ok(Some(Seen {
        scope: scope.pin,
        directory: scope.directory,
        branch: scope.branch,
        experiment: serde_json::to_string(&exp).map_err(db)?,
        attempts: runs::list(conn, card)?,
        candidate: candidate.map(str::to_owned),
    }))
}

/// Call without the board lock.
#[cfg(target_os = "linux")]
fn read_git(seen: Seen, refresh: bool) -> GitFacts {
    let exp = serde_json::from_str::<Experiment>(&seen.experiment).map_err(db);
    let directory = seen.directory.as_deref().ok_or("No enrolled repository.");
    let refreshed = if refresh {
        exp.as_ref().map_err(Clone::clone).and_then(|exp| {
            let branch = exp
                .refresh_branch
                .as_deref()
                .ok_or("Baseline refresh was not approved.")?;
            selection::refresh(directory?, exp, &seen.attempts, branch)
        })
    } else {
        Err(CHANGED.into())
    };
    // Read the head after a refresh, so that a move during it shows.
    let head = directory.map_err(String::from).and_then(|directory| {
        let branch = seen.branch.as_deref().ok_or("No named target branch.")?;
        selection::head(directory, branch)
    });
    let tree = exp.and_then(|exp| {
        let candidate = seen.candidate.as_deref().ok_or("No verified candidate.")?;
        let ranking = selection::rank(&exp, &seen.attempts)?;
        let patch = &exp
            .variants
            .get(field(&ranking["winner"], "variant")?)
            .and_then(|variant| variant.snapshots.last())
            .ok_or("Missing tested patch.")?
            .patch;
        let contract = exp.contract.as_ref().ok_or("Missing approval.")?;
        agents::workspace::verify_tree(
            directory?,
            &contract.baseline,
            candidate,
            patch,
            &contract.edit_paths,
        )
    });
    #[cfg(test)]
    if let Some(hook) = hooks::AFTER_GIT.with(std::cell::RefCell::take) {
        hook();
    }
    GitFacts {
        seen,
        head,
        tree,
        refreshed,
    }
}

/// Call inside the lock: refuse Git results about an older board.
#[cfg(target_os = "linux")]
fn current<'a>(
    git: Option<&'a GitFacts>,
    conn: &Connection,
    project: &str,
    card: &str,
    candidate: Option<&str>,
) -> Result<&'a GitFacts, String> {
    let git = git.ok_or(CHANGED)?;
    if seen(conn, project, card, candidate)?.as_ref() != Some(&git.seen) {
        return Err(CHANGED.into());
    }
    Ok(git)
}

/// The Git work of a publication check. A card without an experiment runs no
/// Git command. Call without the board lock.
pub(crate) fn publication_git(
    board: &crate::board::Board,
    project: &str,
    card: &str,
    candidate: &str,
) -> Result<Option<GitFacts>, String> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (board, project, card, candidate);
        Ok(None)
    }
    #[cfg(target_os = "linux")]
    {
        let read = {
            let conn = board.conn_for_events().map_err(db)?;
            seen(&conn, project, card, Some(candidate))?
        };
        Ok(read.map(|seen| read_git(seen, false)))
    }
}

/// [`publication_git`] for the card that an operator is about to approve.
pub(crate) fn review_git(
    board: &crate::board::Board,
    card: &str,
) -> Result<Option<GitFacts>, String> {
    let project = board.card(card).map_err(db)?.project_id;
    let candidate = {
        let conn = board.conn_for_events().map_err(db)?;
        crate::board::review::experiment_candidate(&conn, card).map_err(db)?
    };
    match candidate {
        Some((revision, _)) => publication_git(board, &project, card, &revision),
        None => Ok(None),
    }
}

/// Ordinary cards need no experiment schema or controller state. For a
/// research card, verify the original decision again in the review transaction.
/// `git` comes from [`publication_git`]. `target` says whether the local target
/// branch must still be at the tested baseline.
pub(crate) fn publication_binding(
    conn: &Connection,
    project: &str,
    card: &str,
    candidate: &str,
    checks: &Value,
    git: Option<&GitFacts>,
    target: bool,
) -> Result<Option<String>, String> {
    if !conn.table_exists(None, "experiments").map_err(db)? {
        return Ok(None);
    }
    let Some(exp) = read(conn, project, card)? else {
        return Ok(None);
    };
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (exp, candidate, checks, git, target);
        Err("Experiment publication requires a Linux controller.".into())
    }
    #[cfg(target_os = "linux")]
    {
        // Records stay when a project turns experiments off; they apply again
        // when it turns them on.
        if !project_enabled(conn, project)? {
            return Ok(None);
        }
        let decision = exp
            .decision
            .as_ref()
            .ok_or("Finish the experiment before publication.")?;
        if decision["outcome"] != "winner" {
            return Err("No eligible experiment winner.".into());
        }
        let git = current(git, conn, project, card, Some(candidate))?;
        let dir = conn
            .path()
            .and_then(|path| Path::new(path).parent())
            .ok_or("Missing controller directory.")?;
        let preview = review::Scope::load(conn, project)?.preview(
            dir,
            conn,
            project,
            &exp,
            &runs::list(conn, card)?,
            target.then_some(&git.head),
        )?;
        // The pin covers the winner. Do not compare the stored floats: their
        // JSON round trip can change the last digit.
        if preview["eligible"] != true || preview["pin"] != decision["preview"] {
            return Err("Experiment winner or target changed. Publication blocked.".into());
        }
        let contract = exp.contract.as_ref().ok_or("Missing approval.")?;
        if checks["base_revision"] != contract.baseline
            || checks["regression"] != "passed"
            || checks["candidate_revision"] != candidate
            || checks["command"] != preview["policy"]["verification"]
        {
            return Err("Verify the winning commit with the current project checks.".into());
        }
        git.tree.clone()?;
        Ok(Some(field(&preview, "pin")?.into()))
    }
}
