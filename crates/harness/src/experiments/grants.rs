//! Durable authority for restricted host shell grants.
//!
//! The host owner (Entropy `Role::Owner`) enrolls one existing pinned SSH
//! worker account per project with a bounded maximum duration and resource
//! caps, and optionally delegates issuance to experiment project owners. An
//! enrollment binds one exact worker, its current registration and its
//! pinned SSH host identity to one account; the account must be that
//! profile's own login user, and only a pinned SSH worker can be enrolled.
//! An approval binds one exact card, task, worker, registration, principal,
//! account, expiry and resource set. Every binding is rechecked on use and
//! on cancellation; a delegated approval also stops when the delegation is
//! revoked, expires, or the delegate loses the project owner role.
//!
//! This module is a durable record and a checker only: it never creates
//! users, never changes host settings and never connects to a host. There
//! is no implicit grant, no sudo, no production access and no GPU; a GPU
//! shell needs a separate real GPU lease.

use super::*;
use std::collections::BTreeMap;

/// Largest bound duration: seven days, like the GPU budget.
const MAX_DURATION_SEC: u64 = 604_800;
/// The resource caps an account may be enrolled with. Anything else is
/// refused: resources are explicit, never implicit.
const RESOURCE_CAPS: [&str; 4] = ["cpus", "memory_mb", "disk_mb", "pids"];

fn now() -> i64 {
    Utc::now().timestamp()
}

fn stamp() -> String {
    Utc::now().to_rfc3339()
}

/// One enrolled restricted SSH account for one specific worker of a project.
/// The enrollment is the owner's attestation of that worker's current
/// registration and pinned SSH host identity under that account.
struct Policy {
    max_duration_sec: u64,
    caps: BTreeMap<String, u64>,
    delegate: bool,
    registration: String,
    host: String,
    fingerprint: String,
}

/// One durable approval: the exact binding plus its lifecycle.
struct Grant {
    id: String,
    project: String,
    card: String,
    task: String,
    worker: String,
    registration: String,
    principal: String,
    account: String,
    duration_sec: i64,
    resources: BTreeMap<String, u64>,
    expires_at: i64,
    issuer: String,
    delegated: bool,
    created_at: String,
    revoked_at: Option<String>,
}

fn account_ok(name: &str) -> bool {
    !name.is_empty()
        && !name.eq_ignore_ascii_case("root")
        && name.bytes().any(|b| b.is_ascii_alphabetic())
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn text_ok(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 128
        && !text.contains('\0')
        && text.bytes().all(|b| b >= 0x20 && b != 0x7f)
}

fn parse_resources(value: Option<&Value>) -> Result<BTreeMap<String, u64>, String> {
    let mut caps = BTreeMap::new();
    let Some(value) = value else {
        return Ok(caps);
    };
    if value.is_null() {
        return Ok(caps);
    }
    let object = value.as_object().ok_or("Resources must be an object.")?;
    for (key, amount) in object {
        if !RESOURCE_CAPS.contains(&key.as_str()) {
            return Err("Unknown resource.".into());
        }
        let amount = amount
            .as_u64()
            .filter(|s| (1..=4_294_967_295).contains(s))
            .ok_or("Invalid resource.")?;
        caps.insert(key.clone(), amount);
    }
    Ok(caps)
}

fn within_caps(granted: &BTreeMap<String, u64>, caps: &BTreeMap<String, u64>) -> bool {
    granted
        .iter()
        .all(|(key, amount)| caps.get(key).is_some_and(|cap| amount <= cap))
}

fn policy_row(
    conn: &Connection,
    project: &str,
    account: &str,
    worker: &str,
) -> Result<Option<Policy>, String> {
    let row: Option<(i64, String, bool, String, String, String)> = conn
        .query_row(
            "SELECT max_duration_sec,resources,delegate,registration,host,fingerprint
             FROM experiment_host_policy
             WHERE project=?1 AND account=?2 AND worker=?3",
            params![project, account, worker],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(db)?;
    let Some((max, resources, delegate, registration, host, fingerprint)) = row else {
        return Ok(None);
    };
    let caps: BTreeMap<String, u64> = serde_json::from_str(&resources).map_err(db)?;
    Ok(Some(Policy {
        max_duration_sec: max as u64,
        caps,
        delegate,
        registration,
        host,
        fingerprint,
    }))
}

fn member_role(
    conn: &Connection,
    project: &str,
    principal: &str,
) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT role FROM experiment_members WHERE project=?1 AND principal=?2",
        params![project, principal],
        |r| r.get(0),
    )
    .optional()
    .map_err(db)
}

fn is_project_owner(conn: &Connection, project: &str, principal: &str) -> Result<bool, String> {
    Ok(member_role(conn, project, principal)?.is_some_and(|role| role == "owner"))
}

fn is_project_member(conn: &Connection, project: &str, principal: &str) -> Result<bool, String> {
    Ok(member_role(conn, project, principal)?.is_some())
}

fn load_grant(conn: &Connection, project: &str, id: &str) -> Result<Option<Grant>, String> {
    let row: Option<(
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
        i64,
        String,
        bool,
        String,
        Option<String>,
    )> = conn
        .query_row(
            "SELECT id,project,card,task,worker,registration,principal,account,
                    duration_sec,resources,expires_at,issuer,delegated,created_at,revoked_at
             FROM experiment_host_grants WHERE project=?1 AND id=?2",
            params![project, id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get::<_, i64>(8)?,
                    r.get(9)?,
                    r.get::<_, i64>(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                    r.get(14)?,
                ))
            },
        )
        .optional()
        .map_err(db)?;
    let Some((
        id,
        project,
        card,
        task,
        worker,
        registration,
        principal,
        account,
        duration_sec,
        resources,
        expires_at,
        issuer,
        delegated,
        created_at,
        revoked_at,
    )) = row
    else {
        return Ok(None);
    };
    let resources: BTreeMap<String, u64> = serde_json::from_str(&resources).map_err(db)?;
    Ok(Some(Grant {
        id,
        project,
        card,
        task,
        worker,
        registration,
        principal,
        account,
        duration_sec,
        resources,
        expires_at,
        issuer,
        delegated,
        created_at,
        revoked_at,
    }))
}

impl Grant {
    fn view(&self) -> Value {
        json!({
            "id": self.id,
            "project": self.project,
            "card": self.card,
            "task": self.task,
            "worker": self.worker,
            "principal": self.principal,
            "account": self.account,
            "duration_sec": self.duration_sec,
            "expires": self.expires_at,
            "resources": self.resources,
            "registration": self.registration,
            "issuer": self.issuer,
            "delegated": self.delegated,
            "created_at": self.created_at,
        })
    }
}

/// The parent authorizes and audits the request envelope; this module
/// enforces the grant-specific authority rules and records the result.
pub(super) fn manage(
    c: &Controller,
    conn: &Connection,
    project: &str,
    actor: &Principal,
    request: &Value,
) -> Result<Value, String> {
    match field(request, "op")? {
        "host_policy" => host_policy(c, conn, project, actor, request),
        "host_grant" => host_grant(c, conn, project, actor, request),
        "host_revoke" => host_revoke(conn, project, actor, request),
        other => Err(format!("Unknown host operation {other}.")),
    }
}

fn host_policy(
    c: &Controller,
    conn: &Connection,
    project: &str,
    actor: &Principal,
    request: &Value,
) -> Result<Value, String> {
    if actor.role != Role::Owner {
        return Err(DENIED.into());
    }
    let account = field(request, "account")?;
    if !account_ok(account) {
        return Err("Invalid account name.".into());
    }
    // An enrollment is bound to one specific worker; removal names it too.
    let worker = field(request, "worker")?;
    if request["remove"].as_bool().unwrap_or(false) {
        let n = conn
            .execute(
                "DELETE FROM experiment_host_policy WHERE project=?1 AND account=?2 AND worker=?3",
                params![project, account, worker],
            )
            .map_err(db)?;
        if n != 1 {
            return Err("Account is not enrolled for this project.".into());
        }
        return Ok(json!({"account": account, "worker": worker, "removed": true}));
    }
    let max_duration = request["max_duration_sec"]
        .as_u64()
        .filter(|s| (1..=MAX_DURATION_SEC).contains(s))
        .ok_or("Invalid max duration.")?;
    let caps = parse_resources(request.get("resources"))?;
    let delegate = match request.get("delegate") {
        None | Some(Value::Null) => false,
        Some(value) => value.as_bool().ok_or("Invalid delegate.")?,
    };
    // The worker must be registered for this project; its current
    // registration is part of the enrollment.
    let registration: String = conn
        .query_row(
            "SELECT registration FROM experiment_workers WHERE project=?1 AND worker=?2",
            params![project, worker],
            |r| r.get(0),
        )
        .map_err(|_| "Worker is not registered for this project.")?;
    // Only a pinned SSH worker is a restricted host, and the enrolled
    // account must be the profile's own login user.
    let pinned = fleet::registry::load(&c.dir.join("experiments/fleet"))?;
    let record = pinned
        .get(worker)
        .ok_or("Worker is not registered for this project.")?;
    let host = record
        .host
        .as_deref()
        .filter(|_| record.kind == fleet::registry::WorkerKind::Ssh)
        .ok_or("Host shells require a pinned SSH worker.")?;
    let profile = fleet::transport::resolve_ssh_profile(&c.dir, host)?;
    if profile.user != account {
        return Err("The account is not the pinned SSH profile login.".into());
    }
    conn.execute(
        "INSERT INTO experiment_host_policy(project,account,worker,registration,host,fingerprint,max_duration_sec,resources,delegate,enrolled_by,enrolled_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
         ON CONFLICT(project,account,worker) DO UPDATE SET max_duration_sec=excluded.max_duration_sec,
             resources=excluded.resources, delegate=excluded.delegate,
             registration=excluded.registration, host=excluded.host,
             fingerprint=excluded.fingerprint,
             enrolled_by=excluded.enrolled_by, enrolled_at=excluded.enrolled_at",
        params![
            project,
            account,
            worker,
            registration,
            profile.host_id,
            profile.fingerprint,
            max_duration as i64,
            json!(caps).to_string(),
            delegate as i64,
            actor.id,
            stamp()
        ],
    )
    .map_err(db)?;
    Ok(json!({
        "account": account,
        "worker": worker,
        "max_duration_sec": max_duration,
        "resources": caps,
        "delegate": delegate,
        "enrolled": true,
    }))
}

fn host_grant(
    c: &Controller,
    conn: &Connection,
    project: &str,
    actor: &Principal,
    request: &Value,
) -> Result<Value, String> {
    let card = field(request, "card")?;
    let task = field(request, "task")?;
    if !text_ok(task) {
        return Err("Invalid task.".into());
    }
    let worker = field(request, "worker")?;
    let principal = field(request, "principal")?;
    let account = field(request, "account")?;
    // Nothing beyond the restricted shell is implicit: a truthy GPU, sudo or
    // production claim is refused outright.
    for key in ["gpu", "sudo", "production"] {
        match request.get(key) {
            None | Some(Value::Null) | Some(Value::Bool(false)) => {}
            Some(_) => {
                return Err(match key {
                    "gpu" => "A GPU shell needs a separate GPU lease.".into(),
                    "sudo" => "Sudo is never part of a restricted host grant.".into(),
                    _ => "Production is never part of a restricted host grant.".into(),
                })
            }
        }
    }
    if let Some(value) = request.get("gpu_seconds") {
        if !value.is_null() && value.as_u64().map_or(true, |s| s > 0) {
            return Err("A GPU shell needs a separate GPU lease.".into());
        }
    }
    // The bound card must exist in this project.
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM cards WHERE id=?1 AND project_id=?2)",
            params![card, project],
            |r| r.get(0),
        )
        .map_err(db)?;
    if !exists {
        return Err("Card not found in project.".into());
    }
    // The worker must be registered and pinned for this project; the current
    // registration is snapshotted into the approval.
    let registration: String = conn
        .query_row(
            "SELECT registration FROM experiment_workers WHERE project=?1 AND worker=?2",
            params![project, worker],
            |r| r.get(0),
        )
        .map_err(|_| "Worker is not registered for this project.")?;
    // Only a pinned SSH worker is a restricted host; a local or outbound
    // worker cannot inherit a host login.
    let pinned = fleet::registry::load(&c.dir.join("experiments/fleet"))?;
    let record = pinned
        .get(worker)
        .ok_or("Worker is not registered for this project.")?;
    let host = record
        .host
        .as_deref()
        .filter(|_| record.kind == fleet::registry::WorkerKind::Ssh)
        .ok_or("Host shells require a pinned SSH worker.")?;
    let profile = fleet::transport::resolve_ssh_profile(&c.dir, host)?;
    // The account must be enrolled for this exact worker, and the
    // enrollment must still bind this worker, its registration and its
    // pinned host identity; the account must be the profile's own login.
    let Some(policy) = policy_row(conn, project, account, worker)? else {
        return Err("Account is not enrolled for this project.".into());
    };
    if policy.registration != registration {
        return Err("The worker registration changed; enroll it again.".into());
    }
    if policy.host != profile.host_id || policy.fingerprint != profile.fingerprint {
        return Err("The pinned host identity changed; enroll it again.".into());
    }
    if profile.user != account {
        return Err("The account is not the pinned SSH profile login.".into());
    }
    // Issuance authority: the host owner, or a project owner while the
    // policy delegates issuance.
    let delegated = actor.role != Role::Owner;
    if delegated {
        if !policy.delegate {
            return Err("Issuance is not delegated for this account.".into());
        }
        if !is_project_owner(conn, project, &actor.id)? {
            return Err(DENIED.into());
        }
        // A delegate may only open host access to an existing project member;
        // the host owner attests any principal.
        if !is_project_member(conn, project, principal)? {
            return Err("The principal is not a project member.".into());
        }
    }
    let duration = request["duration_sec"]
        .as_u64()
        .filter(|s| (1..=MAX_DURATION_SEC).contains(s))
        .ok_or("Invalid duration.")?;
    if duration > policy.max_duration_sec {
        return Err("Duration exceeds the enrolled policy.".into());
    }
    let mut resources = parse_resources(request.get("resources"))?;
    if !within_caps(&resources, &policy.caps) {
        return Err("Resources exceed the enrolled policy.".into());
    }
    for (key, cap) in policy.caps {
        resources.entry(key).or_insert(cap);
    }
    let id = uuid::Uuid::new_v4().to_string();
    let expires_at = now().saturating_add(duration as i64);
    let created_at = stamp();
    conn.execute(
        "INSERT INTO experiment_host_grants(id,project,card,task,worker,registration,principal,account,duration_sec,resources,expires_at,issuer,delegated,created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        params![
            id,
            project,
            card,
            task,
            worker,
            registration,
            principal,
            account,
            duration as i64,
            json!(resources).to_string(),
            expires_at,
            actor.id,
            delegated as i64,
            created_at
        ],
    )
    .map_err(db)?;
    let grant = Grant {
        id,
        project: project.to_string(),
        card: card.to_string(),
        task: task.to_string(),
        worker: worker.to_string(),
        registration,
        principal: principal.to_string(),
        account: account.to_string(),
        duration_sec: duration as i64,
        resources,
        expires_at,
        issuer: actor.id.clone(),
        delegated,
        created_at,
        revoked_at: None,
    };
    Ok(grant.view())
}

fn host_revoke(
    conn: &Connection,
    project: &str,
    actor: &Principal,
    request: &Value,
) -> Result<Value, String> {
    let id = field(request, "id")?;
    let Some(grant) = load_grant(conn, project, id)? else {
        return Err("No such host grant.".into());
    };
    if grant.revoked_at.is_some() {
        return Err("This grant is already revoked.".into());
    }
    // The same issuance authority may revoke: the host owner, or a project
    // owner while the account's policy delegates issuance.
    if actor.role != Role::Owner {
        let Some(policy) = policy_row(conn, project, &grant.account, &grant.worker)? else {
            return Err(DENIED.into());
        };
        if !policy.delegate || !is_project_owner(conn, project, &actor.id)? {
            return Err(DENIED.into());
        }
    }
    let at = stamp();
    let n = conn
        .execute(
            "UPDATE experiment_host_grants SET revoked_at=?3, revoked_by=?4
             WHERE id=?1 AND project=?2 AND revoked_at IS NULL",
            params![id, project, at, actor.id],
        )
        .map_err(db)?;
    if n != 1 {
        return Err("This grant is already revoked.".into());
    }
    Ok(json!({"id": id, "revoked": true}))
}

/// Recheck every binding of one approval before a restricted shell uses it,
/// and again on cancellation. Returns `{account, expires, ...}`.
pub(super) fn check(
    c: &Controller,
    conn: &Connection,
    project: &str,
    actor: &Principal,
    card: &str,
    task: &str,
    worker: &str,
    grant: &str,
) -> Result<Value, String> {
    let Some(record) = load_grant(conn, project, grant)? else {
        return Err("No such host grant.".into());
    };
    if record.revoked_at.is_some() {
        return Err("This grant is revoked.".into());
    }
    // Exact binding: the caller must present the bound card, task and worker.
    if card != record.card || task != record.task || worker != record.worker {
        return Err("The grant does not bind this card, task or worker.".into());
    }
    // The bound principal, or the host owner.
    if actor.id != record.principal && actor.role != Role::Owner {
        return Err("This grant is bound to another principal.".into());
    }
    if record.expires_at <= now() {
        return Err("This grant has expired.".into());
    }
    // The bound card must still exist in the project.
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM cards WHERE id=?1 AND project_id=?2)",
            params![card, project],
            |r| r.get(0),
        )
        .map_err(db)?;
    if !exists {
        return Err("The bound card no longer exists.".into());
    }
    // The pinned worker and its registration must be unchanged.
    let registration: String = conn
        .query_row(
            "SELECT registration FROM experiment_workers WHERE project=?1 AND worker=?2",
            params![project, worker],
            |r| r.get(0),
        )
        .map_err(|_| "The worker registration changed; the grant is void.")?;
    if registration != record.registration {
        return Err("The worker registration changed; the grant is void.".into());
    }
    // The worker must still be pinned, and still a pinned SSH worker.
    let pinned = fleet::registry::load(&c.dir.join("experiments/fleet"))?;
    let host = pinned
        .get(worker)
        .filter(|w| w.kind == fleet::registry::WorkerKind::Ssh)
        .and_then(|w| w.host.as_deref())
        .ok_or("The worker registration changed; the grant is void.")?;
    // The account must still be enrolled for this exact worker, and the
    // enrollment must still bind this worker, its registration and its
    // pinned host identity; the account must still be the profile's login.
    let Some(policy) = policy_row(conn, project, &record.account, &record.worker)? else {
        return Err("The account is no longer enrolled.".into());
    };
    if policy.registration != registration {
        return Err("The worker registration changed; the grant is void.".into());
    }
    let profile = fleet::transport::resolve_ssh_profile(&c.dir, host)?;
    if profile.user != record.account {
        return Err("The account is no longer the pinned SSH profile login.".into());
    }
    if policy.host != profile.host_id || policy.fingerprint != profile.fingerprint {
        return Err("The pinned host identity changed; the grant is void.".into());
    }
    if record.duration_sec as u64 > policy.max_duration_sec
        || !within_caps(&record.resources, &policy.caps)
    {
        return Err("The grant exceeds the current policy.".into());
    }
    // A delegated approval also stops when the delegation is revoked or the
    // delegate loses the project owner role.
    if record.delegated {
        if !policy.delegate {
            return Err("The delegation was revoked.".into());
        }
        if !is_project_owner(conn, project, &record.issuer)? {
            return Err("The delegate lost the project owner role.".into());
        }
    }
    Ok(record.view())
}

pub(super) fn schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS experiment_host_policy(
            project TEXT NOT NULL, account TEXT NOT NULL, worker TEXT NOT NULL,
            registration TEXT NOT NULL, host TEXT NOT NULL, fingerprint TEXT NOT NULL,
            max_duration_sec INTEGER NOT NULL CHECK(max_duration_sec BETWEEN 1 AND 604800),
            resources TEXT NOT NULL, delegate INTEGER NOT NULL CHECK(delegate IN (0,1)),
            enrolled_by TEXT NOT NULL, enrolled_at TEXT NOT NULL,
            PRIMARY KEY(project,account,worker));
        CREATE TABLE IF NOT EXISTS experiment_host_grants(
            id TEXT PRIMARY KEY, project TEXT NOT NULL, card TEXT NOT NULL,
            task TEXT NOT NULL, worker TEXT NOT NULL, registration TEXT NOT NULL,
            principal TEXT NOT NULL, account TEXT NOT NULL,
            duration_sec INTEGER NOT NULL CHECK(duration_sec BETWEEN 1 AND 604800),
            resources TEXT NOT NULL, expires_at INTEGER NOT NULL,
            issuer TEXT NOT NULL, delegated INTEGER NOT NULL CHECK(delegated IN (0,1)),
            created_at TEXT NOT NULL, revoked_at TEXT, revoked_by TEXT);
        CREATE INDEX IF NOT EXISTS experiment_host_grants_card
            ON experiment_host_grants(project,card);
        CREATE INDEX IF NOT EXISTS experiment_host_grants_worker
            ON experiment_host_grants(project,worker);
        CREATE TRIGGER IF NOT EXISTS experiment_member_removed AFTER DELETE ON experiment_members
        BEGIN
          UPDATE experiment_host_grants SET revoked_at=CURRENT_TIMESTAMP, revoked_by='membership'
          WHERE project=OLD.project AND revoked_at IS NULL AND
          (principal=OLD.principal OR (delegated=1 AND issuer=OLD.principal));
        END;
        CREATE TRIGGER IF NOT EXISTS experiment_member_demoted AFTER UPDATE OF role ON experiment_members
        WHEN NEW.role<>OLD.role
        BEGIN
          UPDATE experiment_host_grants SET revoked_at=CURRENT_TIMESTAMP, revoked_by='role'
          WHERE project=OLD.project AND revoked_at IS NULL AND
          ((principal=OLD.principal AND NEW.role='viewer') OR
           (delegated=1 AND issuer=OLD.principal AND NEW.role<>'owner'));
        END;
        ",
    )
    .map_err(db)?;
    // A legacy enrollment table keyed by project and account alone cannot
    // bind a worker: rebuild it. Legacy rows carry no worker binding and
    // authorize nothing until the owner enrolls a worker again.
    let bound: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('experiment_host_policy')
             WHERE name='worker')",
            [],
            |r| r.get(0),
        )
        .map_err(db)?;
    if !bound {
        let tx = conn.unchecked_transaction().map_err(db)?;
        tx.execute_batch(
            "
            UPDATE experiment_host_grants SET revoked_at=CURRENT_TIMESTAMP,revoked_by='unbound-policy'
                WHERE revoked_at IS NULL;
            CREATE TABLE experiment_host_policy_bound(
                project TEXT NOT NULL, account TEXT NOT NULL, worker TEXT NOT NULL,
                registration TEXT NOT NULL, host TEXT NOT NULL, fingerprint TEXT NOT NULL,
                max_duration_sec INTEGER NOT NULL CHECK(max_duration_sec BETWEEN 1 AND 604800),
                resources TEXT NOT NULL, delegate INTEGER NOT NULL CHECK(delegate IN (0,1)),
                enrolled_by TEXT NOT NULL, enrolled_at TEXT NOT NULL,
                PRIMARY KEY(project,account,worker));
            INSERT INTO experiment_host_policy_bound
                (project,account,worker,registration,host,fingerprint,
                 max_duration_sec,resources,delegate,enrolled_by,enrolled_at)
                SELECT project,account,'','','','',
                    max_duration_sec,resources,delegate,enrolled_by,enrolled_at
                FROM experiment_host_policy;
            DROP TABLE experiment_host_policy;
            ALTER TABLE experiment_host_policy_bound RENAME TO experiment_host_policy;
            ",
        )
        .map_err(db)?;
        tx.commit().map_err(db)?;
    }
    // Dropping the old policy table also drops its legacy triggers. Never
    // remove active triggers while other controller processes can write.
    conn.execute_batch(
        "
        CREATE TRIGGER IF NOT EXISTS experiment_host_removed AFTER DELETE ON experiment_host_policy
        BEGIN
          UPDATE experiment_host_grants SET revoked_at=CURRENT_TIMESTAMP, revoked_by='account'
          WHERE project=OLD.project AND account=OLD.account AND worker=OLD.worker
            AND revoked_at IS NULL;
        END;
        CREATE TRIGGER IF NOT EXISTS experiment_host_identity_changed AFTER UPDATE ON experiment_host_policy
        WHEN NEW.registration<>OLD.registration OR NEW.host<>OLD.host OR NEW.fingerprint<>OLD.fingerprint
        BEGIN
          UPDATE experiment_host_grants SET revoked_at=CURRENT_TIMESTAMP, revoked_by='identity'
          WHERE project=OLD.project AND account=OLD.account AND worker=OLD.worker AND revoked_at IS NULL;
        END;
        CREATE TRIGGER IF NOT EXISTS experiment_host_limits_changed AFTER UPDATE ON experiment_host_policy
        BEGIN
          UPDATE experiment_host_grants SET revoked_at=CURRENT_TIMESTAMP, revoked_by='policy'
          WHERE project=OLD.project AND account=OLD.account AND worker=OLD.worker
            AND revoked_at IS NULL AND
            ((delegated=1 AND NEW.delegate=0) OR duration_sec>NEW.max_duration_sec OR
             EXISTS(SELECT 1 FROM json_each(experiment_host_grants.resources) AS cap
                    WHERE cap.value>coalesce(json_extract(NEW.resources,'$.'||cap.key),0)));
        END;
        ",
    )
    .map_err(db)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::auth::Session;

    fn world(name: &str) -> (Controller, String, Session) {
        let c = Controller::open_fixture(&Controller::scratch(name), 1).unwrap();
        let project = c.board.create_project(name).unwrap().id;
        let owner = c
            .auth
            .setup_owner("owner", "fixture-owner-pass")
            .unwrap()
            .unwrap();
        (c, project, owner)
    }

    fn setup(conn: &Connection) {
        super::super::schema(conn).unwrap();
        schema(conn).unwrap();
    }

    /// A signed-in system principal with an experiment project membership.
    fn member(c: &Controller, project: &str, name: &str, member_role: &str) -> Principal {
        let principal = c
            .auth
            .set_password(name, Role::Operator, "fixture-pass")
            .unwrap();
        let conn = c.board.conn_for_events().unwrap();
        setup(&conn);
        conn.execute(
            "INSERT INTO experiment_members VALUES(?1,?2,?3)",
            params![project, principal.id, member_role],
        )
        .unwrap();
        principal
    }

    /// A signed-in system principal with no experiment membership.
    fn plain_user(c: &Controller, name: &str) -> Principal {
        c.auth
            .set_password(name, Role::Operator, "fixture-pass")
            .unwrap()
    }

    /// One synthetic pinned SSH host profile, exactly like the host_shell
    /// fixture: a host-store row whose login is `user`, an owner-only
    /// controller key and a confirmed Ed25519 pin. Nothing connects.
    fn pin_host(c: &Controller, project: &str, host_id: &str, user: &str) {
        let db = Connection::open(c.dir.join("hosts.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS hosts(id TEXT PRIMARY KEY, data TEXT NOT NULL)",
        )
        .unwrap();
        db.execute(
            "INSERT OR IGNORE INTO hosts VALUES(?1,?2)",
            params![
                host_id,
                json!({
                    "id": host_id,
                    "project_id": project,
                    "name": host_id,
                    "address": "127.0.0.1",
                    "user": user,
                    "port": 2222,
                    "key_ref": format!("k-{host_id}"),
                    "tags": [],
                    "hypervisor_id": Value::Null,
                    "runbooks": [],
                    "max_dry_run_minutes": 30,
                    "pin": {
                        "fingerprint": format!("SHA256:{}", host_id),
                        "key": "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI",
                    },
                    "candidate": Value::Null,
                })
                .to_string()
            ],
        )
        .unwrap();
        drop(db);
        let key = c.dir.join("ssh-keys").join(format!("k-{host_id}"));
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, b"fixture-key").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// Edit one host profile in the host store the way an operator would.
    fn edit_host(c: &Controller, host_id: &str, edit: impl FnOnce(&mut Value)) {
        let db = Connection::open(c.dir.join("hosts.db")).unwrap();
        let text: String = db
            .query_row("SELECT data FROM hosts WHERE id=?1", [host_id], |r| {
                r.get(0)
            })
            .unwrap();
        let mut host: Value = serde_json::from_str(&text).unwrap();
        edit(&mut host);
        db.execute(
            "UPDATE hosts SET data=?2 WHERE id=?1",
            params![host_id, host.to_string()],
        )
        .unwrap();
    }

    /// An operator re-pins a host to a different confirmed key.
    fn repin_host(c: &Controller, host_id: &str, fingerprint: &str) {
        edit_host(c, host_id, |host| {
            host["pin"]["fingerprint"] = json!(fingerprint);
        });
    }

    /// Register one pinned SSH worker for the project on a synthetic host
    /// profile whose login is `user`.
    fn enroll(c: &Controller, token: &str, project: &str, worker: &str, host_id: &str, user: &str) {
        pin_host(c, project, host_id, user);
        c.experiment_fleet(
            token,
            json!({"op":"register","project":project,"worker":{
                "id":worker,"kind":"ssh","queue":"none","host":host_id}}),
        )
        .unwrap();
    }

    fn card_of(c: &Controller, project: &str) -> String {
        c.board
            .create_card(project, "host task", "", 0, &[])
            .unwrap()
            .id
    }

    fn do_policy(
        c: &Controller,
        project: &str,
        actor: &Principal,
        request: Value,
    ) -> Result<Value, String> {
        let conn = c.board.conn_for_events().unwrap();
        setup(&conn);
        manage(c, &conn, project, actor, &request)
    }

    fn do_grant(
        c: &Controller,
        project: &str,
        actor: &Principal,
        request: Value,
    ) -> Result<Value, String> {
        let conn = c.board.conn_for_events().unwrap();
        setup(&conn);
        manage(c, &conn, project, actor, &request)
    }

    fn do_revoke(
        c: &Controller,
        project: &str,
        actor: &Principal,
        id: &str,
    ) -> Result<Value, String> {
        let conn = c.board.conn_for_events().unwrap();
        setup(&conn);
        manage(
            c,
            &conn,
            project,
            actor,
            &json!({"op":"host_revoke","id":id}),
        )
    }

    fn do_check(
        c: &Controller,
        project: &str,
        actor: &Principal,
        card: &str,
        task: &str,
        worker: &str,
        id: &str,
    ) -> Result<Value, String> {
        let conn = c.board.conn_for_events().unwrap();
        setup(&conn);
        check(c, &conn, project, actor, card, task, worker, id)
    }

    fn enroll_policy(
        c: &Controller,
        project: &str,
        owner: &Session,
        account: &str,
        worker: &str,
        max_duration: u64,
        resources: Value,
        delegate: bool,
    ) -> Value {
        do_policy(
            c,
            project,
            &owner.principal,
            json!({"op":"host_policy","account":account,"worker":worker,
                "max_duration_sec":max_duration,"resources":resources,"delegate":delegate}),
        )
        .unwrap()
    }

    fn approve(
        c: &Controller,
        project: &str,
        owner: &Session,
        card: &str,
        worker: &str,
        principal: &str,
        duration: u64,
    ) -> Value {
        do_grant(
            c,
            project,
            &owner.principal,
            json!({"op":"host_grant","card":card,"task":"build","worker":worker,
                "principal":principal,"account":"lab","duration_sec":duration}),
        )
        .unwrap()
    }

    #[test]
    fn host_policy_is_owner_only() {
        let (c, project, owner) = world("policy-owner");
        let admin = c
            .auth
            .set_password("admin", Role::Admin, "fixture-pass")
            .unwrap();
        let delegate = member(&c, &project, "delegate", "owner");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        let enroll_req = |actor: &Principal| {
            do_policy(
                &c,
                &project,
                actor,
                json!({"op":"host_policy","account":"lab","worker":"w1",
                    "max_duration_sec":3600,"resources":{"cpus":2},"delegate":false}),
            )
        };
        assert!(
            enroll_req(&admin).is_err(),
            "a system Admin enrolled an account"
        );
        assert!(
            enroll_req(&delegate).is_err(),
            "a project owner enrolled an account"
        );
        let ok = enroll_req(&owner.principal).unwrap();
        assert_eq!(ok["account"], "lab");
        assert_eq!(ok["worker"], "w1");
        assert_eq!(ok["max_duration_sec"], 3600);
        assert_eq!(ok["delegate"], false);
        // Bad requests are refused even for the owner.
        assert!(
            do_policy(
                &c,
                &project,
                &owner.principal,
                json!({"op":"host_policy","account":"lab","worker":"w1","max_duration_sec":0})
            )
            .is_err(),
            "a zero maximum duration was accepted"
        );
        assert!(
            do_policy(
                &c,
                &project,
                &owner.principal,
                json!({"op":"host_policy","account":"-bad","worker":"w1","max_duration_sec":60})
            )
            .is_err(),
            "an invalid account name was accepted"
        );
        assert!(
            do_policy(
                &c,
                &project,
                &owner.principal,
                json!({"op":"host_policy","account":"lab","worker":"w1","max_duration_sec":60,
                    "resources":{"gpu":1}})
            )
            .is_err(),
            "an unknown resource cap was accepted"
        );
        // Removal names one enrolled worker and refuses an unenrolled one.
        assert!(
            do_policy(
                &c,
                &project,
                &owner.principal,
                json!({"op":"host_policy","account":"ghost","worker":"w1","remove":true})
            )
            .is_err(),
            "removal of an unenrolled account succeeded"
        );
        // Removal without naming a worker is refused.
        assert!(
            do_policy(
                &c,
                &project,
                &owner.principal,
                json!({"op":"host_policy","account":"lab","remove":true})
            )
            .is_err(),
            "removal without a worker was accepted"
        );
        let gone = do_policy(
            &c,
            &project,
            &owner.principal,
            json!({"op":"host_policy","account":"lab","worker":"w1","remove":true}),
        )
        .unwrap();
        assert_eq!(gone["removed"], true);
    }

    #[test]
    fn grant_and_check_bind_exactly() {
        let (c, project, owner) = world("grant-binding");
        let user = member(&c, &project, "user", "contributor");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        let card = card_of(&c, &project);
        enroll_policy(
            &c,
            &project,
            &owner,
            "lab",
            "w1",
            3600,
            json!({"cpus":2,"memory_mb":4096}),
            false,
        );
        let approved = do_grant(
            &c,
            &project,
            &owner.principal,
            json!({
            "op":"host_grant","card":card,"task":"build","worker":"w1",
            "principal":user.id,"account":"lab","duration_sec":600,
            "resources":{"cpus":1,"memory_mb":2048}}),
        )
        .unwrap();
        let id = approved["id"].as_str().unwrap().to_string();
        assert_eq!(approved["account"], "lab");
        assert_eq!(approved["delegated"], false);
        let issued = approved["expires"].as_i64().unwrap();
        assert!(issued > Utc::now().timestamp());

        // The bound principal may use it; the result carries the account and expiry.
        let ok = do_check(&c, &project, &user, &card, "build", "w1", &id).unwrap();
        assert_eq!(ok["account"], "lab");
        assert_eq!(ok["expires"], issued);
        assert_eq!(ok["card"], card);
        assert_eq!(ok["task"], "build");
        assert_eq!(ok["worker"], "w1");

        // The host owner may also verify it.
        assert!(do_check(&c, &project, &owner.principal, &card, "build", "w1", &id).is_ok());

        // Any other principal is refused.
        let outsider = member(&c, &project, "outsider", "viewer");
        assert!(
            do_check(&c, &project, &outsider, &card, "build", "w1", &id).is_err(),
            "another principal used the grant"
        );

        // Exact card, task and worker bindings.
        let other_card = card_of(&c, &project);
        assert!(
            do_check(&c, &project, &user, &other_card, "build", "w1", &id).is_err(),
            "another card used the grant"
        );
        assert!(
            do_check(&c, &project, &user, &card, "cleanup", "w1", &id).is_err(),
            "another task used the grant"
        );
        enroll(&c, &owner.token, &project, "w2", "host-b", "lab");
        assert!(
            do_check(&c, &project, &user, &card, "build", "w2", &id).is_err(),
            "another worker used the grant"
        );

        // An unknown grant is refused.
        assert!(
            do_check(&c, &project, &user, &card, "build", "w1", "missing-grant").is_err(),
            "an unknown grant was accepted"
        );
    }

    #[test]
    fn grant_requires_enrolled_account_registered_worker_and_own_card() {
        let (c, project, owner) = world("grant-gates");
        let user = member(&c, &project, "user", "contributor");
        let other_project = c.board.create_project("gates-other").unwrap().id;
        let other_card = card_of(&c, &other_project);
        let card = card_of(&c, &project);
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        let base = json!({"op":"host_grant","card":card,"task":"build","worker":"w1",
            "principal":user.id,"account":"lab","duration_sec":60});

        // The account is not enrolled yet.
        assert!(
            do_grant(&c, &project, &owner.principal, base.clone()).is_err(),
            "a grant preceded enrollment"
        );
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), false);

        // A foreign project's card cannot be bound.
        let mut foreign = base.clone();
        foreign["card"] = json!(other_card);
        assert!(
            do_grant(&c, &project, &owner.principal, foreign).is_err(),
            "a foreign card was bound"
        );

        // An unregistered worker cannot be bound.
        let mut stranger = base.clone();
        stranger["worker"] = json!("ghost");
        assert!(
            do_grant(&c, &project, &owner.principal, stranger).is_err(),
            "an unregistered worker was bound"
        );

        // Missing fields are refused.
        let mut no_task = base.clone();
        no_task.as_object_mut().unwrap().remove("task");
        assert!(
            do_grant(&c, &project, &owner.principal, no_task).is_err(),
            "a grant without a task was accepted"
        );

        let ok = do_grant(&c, &project, &owner.principal, base).unwrap();
        assert_eq!(ok["account"], "lab");
    }

    #[test]
    fn grant_bounds_duration_and_resources() {
        let (c, project, owner) = world("grant-bounds");
        let user = member(&c, &project, "user", "contributor");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        let card = card_of(&c, &project);
        enroll_policy(
            &c,
            &project,
            &owner,
            "lab",
            "w1",
            600,
            json!({"cpus":2,"memory_mb":4096}),
            false,
        );
        let base = json!({"op":"host_grant","card":card,"task":"build","worker":"w1",
            "principal":user.id,"account":"lab","duration_sec":60,
            "resources":{"cpus":1,"memory_mb":2048}});
        assert!(
            do_grant(&c, &project, &owner.principal, base.clone()).is_ok(),
            "a bounded grant was refused"
        );

        // Duration beyond the enrolled maximum is refused.
        let mut omitted = base.clone();
        omitted["resources"] = json!({"cpus":1});
        let grant = do_grant(&c, &project, &owner.principal, omitted).unwrap();
        assert_eq!(
            grant["resources"]["memory_mb"], 4096,
            "omitting a cap must not remove it"
        );
        let mut too_long = base.clone();
        too_long["duration_sec"] = json!(601);
        assert!(
            do_grant(&c, &project, &owner.principal, too_long).is_err(),
            "an over-long duration was granted"
        );
        let mut zero = base.clone();
        zero["duration_sec"] = json!(0);
        assert!(
            do_grant(&c, &project, &owner.principal, zero).is_err(),
            "a zero duration was granted"
        );

        // Resources beyond the enrolled caps are refused, and unknown or
        // unenrolled resources do not exist.
        let mut over = base.clone();
        over["resources"] = json!({"cpus":3});
        assert!(
            do_grant(&c, &project, &owner.principal, over).is_err(),
            "over-cap resources were granted"
        );
        let mut unknown = base.clone();
        unknown["resources"] = json!({"gpus":1});
        assert!(
            do_grant(&c, &project, &owner.principal, unknown).is_err(),
            "an unknown resource was granted"
        );
        let mut unenrolled = base.clone();
        unenrolled["resources"] = json!({"pids":10});
        assert!(
            do_grant(&c, &project, &owner.principal, unenrolled).is_err(),
            "an unenrolled resource was granted"
        );
    }

    #[test]
    fn grant_refuses_gpu_sudo_and_production() {
        let (c, project, owner) = world("grant-restricted");
        let user = member(&c, &project, "user", "contributor");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        let card = card_of(&c, &project);
        enroll_policy(&c, &project, &owner, "lab", "w1", 600, json!({}), false);
        let base = json!({"op":"host_grant","card":card,"task":"build","worker":"w1",
            "principal":user.id,"account":"lab","duration_sec":60});
        for key in ["gpu", "sudo", "production"] {
            let mut request = base.clone();
            request[key] = json!(true);
            let error = do_grant(&c, &project, &owner.principal, request).unwrap_err();
            assert!(!error.is_empty(), "a truthy {key} claim was accepted");
        }
        let gpu_error = {
            let mut request = base.clone();
            request["gpu"] = json!(true);
            do_grant(&c, &project, &owner.principal, request).unwrap_err()
        };
        assert!(
            gpu_error.contains("GPU lease"),
            "GPU refusal must name the lease: {gpu_error}"
        );
        let mut gpu_seconds = base.clone();
        gpu_seconds["gpu_seconds"] = json!(5);
        assert!(
            do_grant(&c, &project, &owner.principal, gpu_seconds).is_err(),
            "GPU seconds inside a restricted grant"
        );
        // Explicitly restricted requests are still granted.
        let mut plain = base.clone();
        plain["gpu"] = json!(false);
        plain["sudo"] = json!(false);
        plain["production"] = json!(false);
        assert!(
            do_grant(&c, &project, &owner.principal, plain).is_ok(),
            "an explicitly restricted grant was refused"
        );
    }

    #[test]
    fn expiry_stops_use() {
        let (c, project, owner) = world("grant-expiry");
        let user = member(&c, &project, "user", "contributor");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        let card = card_of(&c, &project);
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), false);
        let approved = approve(&c, &project, &owner, &card, "w1", &user.id, 600);
        let id = approved["id"].as_str().unwrap().to_string();
        assert!(do_check(&c, &project, &user, &card, "build", "w1", &id).is_ok());
        // Travel past the expiry without waiting for the clock.
        let conn = c.board.conn_for_events().unwrap();
        conn.execute(
            "UPDATE experiment_host_grants SET expires_at=0 WHERE id=?1",
            [id.as_str()],
        )
        .unwrap();
        drop(conn);
        let error = do_check(&c, &project, &user, &card, "build", "w1", &id).unwrap_err();
        assert!(
            error.contains("expired"),
            "expiry must be reported: {error}"
        );
    }

    #[test]
    fn re_registration_voids_the_grant() {
        let (c, project, owner) = world("grant-registration");
        let user = member(&c, &project, "user", "contributor");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        let card = card_of(&c, &project);
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), false);
        let approved = approve(&c, &project, &owner, &card, "w1", &user.id, 600);
        let id = approved["id"].as_str().unwrap().to_string();
        assert!(do_check(&c, &project, &user, &card, "build", "w1", &id).is_ok());
        // Re-registering the same worker rotates its registration.
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        let error = do_check(&c, &project, &user, &card, "build", "w1", &id).unwrap_err();
        assert!(
            error.contains("registration"),
            "rotation must be reported: {error}"
        );
        // Removing the worker voids the grant too.
        c.experiment_fleet(&owner.token, json!({"op":"remove","id":"w1"}))
            .unwrap();
        assert!(
            do_check(&c, &project, &user, &card, "build", "w1", &id).is_err(),
            "a removed worker kept its grant"
        );
    }

    #[test]
    fn revoke_is_durable_and_gated() {
        let (c, project, owner) = world("grant-revoke");
        let user = member(&c, &project, "user", "contributor");
        let delegate = member(&c, &project, "delegate", "owner");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        let card = card_of(&c, &project);
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), false);
        let approved = approve(&c, &project, &owner, &card, "w1", &user.id, 600);
        let id = approved["id"].as_str().unwrap().to_string();

        // Neither the bound principal nor a delegate without delegation may
        // revoke; the host owner may.
        assert!(
            do_revoke(&c, &project, &user, &id).is_err(),
            "a contributor revoked a grant"
        );
        assert!(
            do_revoke(&c, &project, &delegate, &id).is_err(),
            "a delegate revoked without delegation"
        );
        let revoked = do_revoke(&c, &project, &owner.principal, &id).unwrap();
        assert_eq!(revoked["revoked"], true);
        let error = do_check(&c, &project, &user, &card, "build", "w1", &id).unwrap_err();
        assert!(
            error.contains("revoked"),
            "revocation must be reported: {error}"
        );
        // Double revocation and unknown ids are refused.
        assert!(
            do_revoke(&c, &project, &owner.principal, &id).is_err(),
            "a grant was revoked twice"
        );
        assert!(
            do_revoke(&c, &project, &owner.principal, "missing").is_err(),
            "an unknown grant was revoked"
        );
    }

    #[test]
    fn delegated_grants_stop_with_the_delegate() {
        let (c, project, owner) = world("grant-delegate");
        let delegate = member(&c, &project, "delegate", "owner");
        let user = member(&c, &project, "user", "contributor");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        let card = card_of(&c, &project);
        let base = json!({"op":"host_grant","card":card,"task":"build","worker":"w1",
            "principal":user.id,"account":"lab","duration_sec":600});

        // Without delegation, only the host owner may issue.
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), false);
        assert!(
            do_grant(&c, &project, &delegate, base.clone()).is_err(),
            "a delegate issued without delegation"
        );
        let owner_issued = do_grant(&c, &project, &owner.principal, base.clone()).unwrap();
        assert_eq!(owner_issued["delegated"], false);
        let owner_id = owner_issued["id"].as_str().unwrap().to_string();
        assert!(
            do_check(&c, &project, &user, &card, "build", "w1", &owner_id).is_ok(),
            "an owner-issued grant stopped working"
        );

        // Delegation on: the project owner may issue; the grant is marked.
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), true);
        let delegated = do_grant(&c, &project, &delegate, base.clone()).unwrap();
        assert_eq!(delegated["delegated"], true);
        let delegated_id = delegated["id"].as_str().unwrap().to_string();
        assert!(do_check(&c, &project, &user, &card, "build", "w1", &delegated_id).is_ok());

        // A delegate cannot open host access to a non-member; the owner can.
        let outsider = plain_user(&c, "outsider");
        let mut to_outsider = base.clone();
        to_outsider["principal"] = json!(outsider.id);
        assert!(
            do_grant(&c, &project, &delegate, to_outsider.clone()).is_err(),
            "a delegate granted to a non-member"
        );
        assert!(
            do_grant(&c, &project, &owner.principal, to_outsider).is_ok(),
            "the owner was blocked from a principal"
        );

        // The delegate loses the project owner role: his approvals stop,
        // the owner-issued one does not depend on him.
        let conn = c.board.conn_for_events().unwrap();
        conn.execute(
            "DELETE FROM experiment_members WHERE project=?1 AND principal=?2",
            params![project, delegate.id],
        )
        .unwrap();
        drop(conn);
        let error = do_check(&c, &project, &user, &card, "build", "w1", &delegated_id).unwrap_err();
        assert!(
            error.contains("revoked"),
            "role loss must be reported: {error}"
        );
        assert!(
            do_check(&c, &project, &user, &card, "build", "w1", &owner_id).is_ok(),
            "an owner-issued grant died with the delegate"
        );

        // Restoring the role must not restore a prior approval.
        let conn = c.board.conn_for_events().unwrap();
        conn.execute(
            "INSERT INTO experiment_members VALUES(?1,?2,'owner')",
            params![project, delegate.id],
        )
        .unwrap();
        drop(conn);
        assert!(
            do_check(&c, &project, &user, &card, "build", "w1", &delegated_id).is_err(),
            "a restored role revived a revoked approval"
        );
        let renewed = do_grant(&c, &project, &delegate, base).unwrap();
        let delegated_id = renewed["id"].as_str().unwrap();
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), false);
        let error = do_check(&c, &project, &user, &card, "build", "w1", &delegated_id).unwrap_err();
        assert!(
            error.contains("revoked"),
            "delegation revocation must be reported: {error}"
        );
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), true);
        assert!(do_check(&c, &project, &user, &card, "build", "w1", delegated_id).is_err());
        assert!(
            do_check(&c, &project, &user, &card, "build", "w1", &owner_id).is_ok(),
            "an owner-issued grant died with the delegation"
        );
    }

    #[test]
    fn policy_changes_reach_live_grants() {
        let (c, project, owner) = world("grant-policy-change");
        let user = member(&c, &project, "user", "contributor");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        let card = card_of(&c, &project);
        enroll_policy(
            &c,
            &project,
            &owner,
            "lab",
            "w1",
            3600,
            json!({"cpus":2,"memory_mb":4096}),
            false,
        );
        let approved = do_grant(
            &c,
            &project,
            &owner.principal,
            json!({
            "op":"host_grant","card":card,"task":"build","worker":"w1",
            "principal":user.id,"account":"lab","duration_sec":600,
            "resources":{"cpus":1,"memory_mb":2048}}),
        )
        .unwrap();
        let id = approved["id"].as_str().unwrap().to_string();
        assert!(do_check(&c, &project, &user, &card, "build", "w1", &id).is_ok());

        // Tightening the caps below the granted resources voids live grants.
        enroll_policy(
            &c,
            &project,
            &owner,
            "lab",
            "w1",
            3600,
            json!({"cpus":1}),
            false,
        );
        let error = do_check(&c, &project, &user, &card, "build", "w1", &id).unwrap_err();
        assert!(
            error.contains("revoked"),
            "cap tightening must be reported: {error}"
        );

        // Removing the account's binding to its worker voids them too.
        do_policy(
            &c,
            &project,
            &owner.principal,
            json!({"op":"host_policy","account":"lab","worker":"w1","remove":true}),
        )
        .unwrap();
        let error = do_check(&c, &project, &user, &card, "build", "w1", &id).unwrap_err();
        assert!(
            error.contains("revoked"),
            "account removal must be reported: {error}"
        );
    }

    #[test]
    fn grants_are_scoped_to_their_project() {
        let (c, project, owner) = world("grant-scope");
        let other = c.board.create_project("scope-other").unwrap().id;
        let user = member(&c, &project, "user", "contributor");
        member(&c, &other, "user", "contributor");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        let card = card_of(&c, &project);
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), false);
        let approved = approve(&c, &project, &owner, &card, "w1", &user.id, 600);
        let id = approved["id"].as_str().unwrap().to_string();

        // The other project has neither the enrollment nor the grant.
        assert!(
            do_check(&c, &other, &user, &card, "build", "w1", &id).is_err(),
            "a grant crossed projects"
        );
        // The other project enrolls its own pinned SSH worker.
        enroll(&c, &owner.token, &other, "w-other", "host-b", "lab");
        enroll_policy(&c, &other, &owner, "lab", "w-other", 60, json!({}), false);
        let mut request = json!({"op":"host_grant","card":card,"task":"build","worker":"w1",
            "principal":user.id,"account":"lab","duration_sec":60});
        assert!(
            do_grant(&c, &other, &owner.principal, request.clone()).is_err(),
            "a card from another project was bound"
        );
        request["card"] = json!(card_of(&c, &other));
        assert!(
            do_grant(&c, &other, &owner.principal, request).is_err(),
            "a worker from another project was bound"
        );
    }

    #[test]
    fn grants_survive_a_controller_restart() {
        let dir = Controller::scratch("grant-restart");
        let project;
        let card;
        let id;
        let user;
        let owner_principal;
        {
            let c = Controller::open_fixture(&dir, 1).unwrap();
            project = c.board.create_project("restart").unwrap().id;
            let owner = c
                .auth
                .setup_owner("owner", "fixture-owner-pass")
                .unwrap()
                .unwrap();
            owner_principal = owner.principal.clone();
            user = member(&c, &project, "user", "contributor");
            enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
            card = card_of(&c, &project);
            enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), false);
            let approved = approve(&c, &project, &owner, &card, "w1", &user.id, 600);
            id = approved["id"].as_str().unwrap().to_string();
        }
        // A restart over the same directory keeps the durable authority.
        let c = Controller::open_quiet(&dir, 1).unwrap();
        let ok = do_check(&c, &project, &user, &card, "build", "w1", &id).unwrap();
        assert_eq!(ok["account"], "lab");
        assert_eq!(ok["card"], card);
        // The owner identity survived too.
        assert!(do_check(&c, &project, &owner_principal, &card, "build", "w1", &id).is_ok());
    }

    /// An enrollment binds one specific worker: another registered worker
    /// with the same login cannot inherit it.
    #[test]
    fn enrollment_binds_one_worker_so_the_same_login_cannot_inherit() {
        let (c, project, owner) = world("grant-one-worker");
        let user = member(&c, &project, "user", "contributor");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        enroll(&c, &owner.token, &project, "w2", "host-b", "lab");
        let card = card_of(&c, &project);
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), false);
        let granted = do_grant(
            &c,
            &project,
            &owner.principal,
            json!({"op":"host_grant","card":card,"task":"build","worker":"w1",
                "principal":user.id,"account":"lab","duration_sec":60}),
        )
        .unwrap();
        let id = granted["id"].as_str().unwrap().to_string();
        assert!(do_check(&c, &project, &user, &card, "build", "w1", &id).is_ok());
        // The same account on another registered worker has no enrollment.
        let intruder = do_grant(
            &c,
            &project,
            &owner.principal,
            json!({"op":"host_grant","card":card,"task":"build","worker":"w2",
                "principal":user.id,"account":"lab","duration_sec":60}),
        );
        assert!(
            intruder.is_err(),
            "another worker with the same login inherited the enrollment: {intruder:?}"
        );
        // Enrolling the second worker is the owner's explicit new
        // attestation, and then its grant works on its own binding.
        enroll_policy(&c, &project, &owner, "lab", "w2", 3600, json!({}), false);
        let second = do_grant(
            &c,
            &project,
            &owner.principal,
            json!({"op":"host_grant","card":card,"task":"build","worker":"w2",
                "principal":user.id,"account":"lab","duration_sec":60}),
        )
        .unwrap();
        assert!(do_check(
            &c,
            &project,
            &user,
            &card,
            "build",
            "w2",
            second["id"].as_str().unwrap()
        )
        .is_ok());
    }

    /// Only a pinned SSH worker can be enrolled or granted: a local or an
    /// outbound worker is not a pinned restricted shell.
    #[test]
    fn only_a_pinned_ssh_worker_can_be_enrolled_or_granted() {
        let (c, project, owner) = world("grant-ssh-only");
        let user = member(&c, &project, "user", "contributor");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        let card = card_of(&c, &project);
        // An outbound worker dials the controller: it is no pinned host.
        c.experiment_fleet(
            &owner.token,
            json!({"op":"register","project":project,"worker":{
                "id":"w-out","kind":"outbound","queue":"none","token":"t".repeat(32)}}),
        )
        .unwrap();
        assert!(
            do_policy(
                &c,
                &project,
                &owner.principal,
                json!({"op":"host_policy","account":"lab","worker":"w-out",
                    "max_duration_sec":3600,"resources":json!({}),"delegate":false}),
            )
            .is_err(),
            "an outbound worker was enrolled"
        );
        // A local worker runs on the controller host: also no pinned host.
        c.experiment_fleet(
            &owner.token,
            json!({"op":"register","project":project,"worker":{
                "id":"w-loc","kind":"local","queue":"none","unconfined_local":true,"token":"t".repeat(32),
                "binary":"/bin/true"}}),
        )
        .unwrap();
        assert!(
            do_policy(
                &c,
                &project,
                &owner.principal,
                json!({"op":"host_policy","account":"lab","worker":"w-loc",
                    "max_duration_sec":3600,"resources":json!({}),"delegate":false}),
            )
            .is_err(),
            "a local worker was enrolled"
        );
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), false);
        // Even a registered worker of another kind cannot be granted.
        for worker in ["w-out", "w-loc"] {
            let request = json!({"op":"host_grant","card":card,"task":"build",
                "worker":worker,"principal":user.id,"account":"lab","duration_sec":60});
            assert!(
                do_grant(&c, &project, &owner.principal, request).is_err(),
                "a non-SSH worker was granted host access: {worker}"
            );
        }
    }

    /// The pinned host identity is part of the binding: re-pinning the host
    /// voids live grants and blocks new ones until the owner enrolls again.
    #[test]
    fn the_pinned_host_identity_is_part_of_the_binding() {
        let (c, project, owner) = world("grant-host-identity");
        let user = member(&c, &project, "user", "contributor");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        let card = card_of(&c, &project);
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), false);
        let request = || {
            json!({"op":"host_grant","card":card,"task":"build","worker":"w1",
                "principal":user.id,"account":"lab","duration_sec":60})
        };
        let granted = do_grant(&c, &project, &owner.principal, request()).unwrap();
        let id = granted["id"].as_str().unwrap().to_string();
        assert!(do_check(&c, &project, &user, &card, "build", "w1", &id).is_ok());
        // The operator re-pins the host to a different confirmed key: the
        // identity the grant was bound to is gone.
        repin_host(&c, "host-a", "SHA256:replaced");
        let error = do_check(&c, &project, &user, &card, "build", "w1", &id).unwrap_err();
        assert!(
            error.contains("host"),
            "the host identity change must be reported: {error}"
        );
        // A new grant is refused too, until the owner enrolls the host again.
        assert!(
            do_grant(&c, &project, &owner.principal, request()).is_err(),
            "a re-pinned host kept authorizing grants"
        );
        // Re-enrolling attests the new identity: new grants work again.
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), false);
        assert!(
            do_check(&c, &project, &user, &card, "build", "w1", &id).is_err(),
            "re-enrolling a new fingerprint revived an old grant"
        );
        let renewed = do_grant(&c, &project, &owner.principal, request()).unwrap();
        assert!(do_check(
            &c,
            &project,
            &user,
            &card,
            "build",
            "w1",
            renewed["id"].as_str().unwrap()
        )
        .is_ok());
    }

    /// The enrolled account must be the pinned profile's own login user, at
    /// enrollment, at issuance and at every check.
    #[test]
    fn schema_does_not_replace_active_revocation_triggers_on_every_request() {
        let conn = Connection::open_in_memory().unwrap();
        setup(&conn);
        let version = || {
            conn.query_row("PRAGMA schema_version", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        let before = version();
        setup(&conn);
        assert_eq!(version(), before);
    }

    #[test]
    fn the_account_must_be_the_pinned_profile_login() {
        let (c, project, owner) = world("grant-account-binding");
        let user = member(&c, &project, "user", "contributor");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        // Another host whose login is someone else.
        enroll(&c, &owner.token, &project, "w2", "host-b", "dev");
        let card = card_of(&c, &project);
        // Enrolling a worker under an account its profile does not use fails.
        assert!(
            do_policy(
                &c,
                &project,
                &owner.principal,
                json!({"op":"host_policy","account":"lab","worker":"w2",
                    "max_duration_sec":3600,"resources":json!({}),"delegate":false}),
            )
            .is_err(),
            "an account that is not the profile login was enrolled"
        );
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), false);
        let granted = do_grant(
            &c,
            &project,
            &owner.principal,
            json!({"op":"host_grant","card":card,"task":"build","worker":"w1",
                "principal":user.id,"account":"lab","duration_sec":60}),
        )
        .unwrap();
        let id = granted["id"].as_str().unwrap().to_string();
        // The host login changes under the live grant.
        edit_host(&c, "host-a", |host| {
            host["user"] = json!("dev");
        });
        let error = do_check(&c, &project, &user, &card, "build", "w1", &id).unwrap_err();
        assert!(
            error.contains("account"),
            "the account binding must be reported: {error}"
        );
        // A new grant under the old account is refused too.
        assert!(
            do_grant(
                &c,
                &project,
                &owner.principal,
                json!({"op":"host_grant","card":card,"task":"build","worker":"w1",
                    "principal":user.id,"account":"lab","duration_sec":60}),
            )
            .is_err(),
            "a changed host login kept authorizing grants"
        );
    }

    /// Removal names one enrolled worker and revokes only that binding.
    #[test]
    fn removal_needs_the_worker_and_revokes_only_that_binding() {
        let (c, project, owner) = world("grant-removal");
        let user = member(&c, &project, "user", "contributor");
        enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
        enroll(&c, &owner.token, &project, "w2", "host-b", "lab");
        let card = card_of(&c, &project);
        enroll_policy(&c, &project, &owner, "lab", "w1", 3600, json!({}), false);
        enroll_policy(&c, &project, &owner, "lab", "w2", 3600, json!({}), false);
        let grant_of = |worker: &str| {
            do_grant(
                &c,
                &project,
                &owner.principal,
                json!({"op":"host_grant","card":card,"task":"build","worker":worker,
                    "principal":user.id,"account":"lab","duration_sec":60}),
            )
            .unwrap()["id"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let first_id = grant_of("w1");
        let second_id = grant_of("w2");
        // Removal without naming a worker is refused.
        assert!(
            do_policy(
                &c,
                &project,
                &owner.principal,
                json!({"op":"host_policy","account":"lab","remove":true}),
            )
            .is_err(),
            "removal without a worker was accepted"
        );
        // Removing one worker's binding revokes only that worker's grants.
        do_policy(
            &c,
            &project,
            &owner.principal,
            json!({"op":"host_policy","account":"lab","worker":"w2","remove":true}),
        )
        .unwrap();
        let error = do_check(&c, &project, &user, &card, "build", "w2", &second_id).unwrap_err();
        assert!(
            error.contains("revoked"),
            "the removed binding must be reported: {error}"
        );
        assert!(
            do_check(&c, &project, &user, &card, "build", "w1", &first_id).is_ok(),
            "another worker's grant died with the removal"
        );
        // The removed binding is gone: re-removal and a new grant both fail.
        assert!(
            do_policy(
                &c,
                &project,
                &owner.principal,
                json!({"op":"host_policy","account":"lab","worker":"w2","remove":true}),
            )
            .is_err(),
            "a removed binding was removed again"
        );
        assert!(
            do_grant(
                &c,
                &project,
                &owner.principal,
                json!({"op":"host_grant","card":card,"task":"build","worker":"w2",
                    "principal":user.id,"account":"lab","duration_sec":60}),
            )
            .is_err(),
            "a removed binding kept authorizing grants"
        );
    }

    /// A legacy enrollment table keyed by project and account alone is
    /// rebuilt: its rows bind no worker and authorize nothing until the
    /// owner enrolls a worker again.
    #[test]
    fn a_legacy_enrollment_binds_no_worker_until_re_enrolled() {
        let dir = Controller::scratch("grant-legacy");
        let project;
        let card;
        let user;
        let owner_principal;
        {
            let c = Controller::open_fixture(&dir, 1).unwrap();
            project = c.board.create_project("legacy").unwrap().id;
            let owner = c
                .auth
                .setup_owner("owner", "fixture-owner-pass")
                .unwrap()
                .unwrap();
            owner_principal = owner.principal.clone();
            // The old enrollment table, exactly as the old schema left it,
            // with one account-wide enrollment and the old trigger.
            let conn = c.board.conn_for_events().unwrap();
            conn.execute_batch(
                "CREATE TABLE experiment_host_policy(
                    project TEXT NOT NULL, account TEXT NOT NULL,
                    max_duration_sec INTEGER NOT NULL CHECK(max_duration_sec BETWEEN 1 AND 604800),
                    resources TEXT NOT NULL, delegate INTEGER NOT NULL CHECK(delegate IN (0,1)),
                    enrolled_by TEXT NOT NULL, enrolled_at TEXT NOT NULL,
                    PRIMARY KEY(project,account));
                 CREATE TRIGGER experiment_host_removed AFTER DELETE ON experiment_host_policy
                 BEGIN
                   UPDATE experiment_host_grants SET revoked_at=CURRENT_TIMESTAMP,
                     revoked_by='account'
                   WHERE project=OLD.project AND account=OLD.account AND revoked_at IS NULL;
                 END;",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO experiment_host_policy
                    VALUES(?1,'lab',3600,'{}',0,'owner','2026-01-01T00:00:00Z')",
                params![project],
            )
            .unwrap();
            drop(conn);
            user = member(&c, &project, "user", "contributor");
            enroll(&c, &owner.token, &project, "w1", "host-a", "lab");
            card = card_of(&c, &project);
        }
        // The first schema run over the legacy directory migrates it; the
        // legacy account-wide enrollment binds no worker.
        let c = Controller::open_quiet(&dir, 1).unwrap();
        let request = json!({"op":"host_grant","card":card,"task":"build","worker":"w1",
            "principal":user.id,"account":"lab","duration_sec":60});
        assert!(
            do_grant(&c, &project, &owner_principal, request.clone()).is_err(),
            "a legacy account-wide enrollment authorized a grant"
        );
        // The owner enrolls the worker again: now its binding is real and
        // grants work.
        do_policy(
            &c,
            &project,
            &owner_principal,
            json!({"op":"host_policy","account":"lab","worker":"w1",
                "max_duration_sec":3600,"resources":json!({}),"delegate":false}),
        )
        .unwrap();
        let granted = do_grant(&c, &project, &owner_principal, request).unwrap();
        let id = granted["id"].as_str().unwrap().to_string();
        assert!(do_check(&c, &project, &user, &card, "build", "w1", &id).is_ok());
    }
}
