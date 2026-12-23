//! An approval is single-use. Reserve the full task ceiling before any
//! provider I/O. Only a known terminal outcome releases unused funds.
use super::*;

#[cfg(target_os = "linux")]
mod runtime;
#[cfg(target_os = "linux")]
pub(super) mod workspace;
#[cfg(target_os = "linux")]
pub(super) use runtime::{admit, execute};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Limits {
    provider: String,
    scope: String,
    turns: u32,
    micros: i64,
    deadline: i64,
    #[serde(default)]
    acknowledge_open_egress: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    commands: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bridge: Option<Bridge>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bridge {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    registration: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    policy: Option<Billing>,
    protocol: String,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Billing {
    FlatRateNoOverage,
    HardCap,
}

impl Bridge {
    fn validate_selection(&self, scope: &str) -> Result<(), String> {
        if !matches!(self.protocol.as_str(), "codex" | "acp") {
            return Err("Unsupported bridge protocol.".into());
        }
        match (scope,self.registration.as_deref(),self.account.as_deref(),self.policy){
            ("none",Some(name),None,None) if !name.is_empty()=>Ok(()),
            ("personal"|"project",None,Some(pin),Some(_)) if pin.len()==64 && pin.bytes().all(|b|b.is_ascii_hexdigit())=>Ok(()),
            _=>Err("Select an offline registration or a specific bridge account and billing safeguard.".into())
        }
    }

    // External protocols cannot reliably report billable usage. Never infer
    // a zero price from a missing report or use the controller's own login.
    fn registration(
        &self,
        c: &Controller,
        limits: &Limits,
        model: &str,
    ) -> Result<(crate::acp_client::AcpAgentRecord, String), String> {
        if !matches!(self.protocol.as_str(), "codex" | "acp")
            || limits.scope != "none"
            || !c
                .pricing
                .overrides()?
                .iter()
                .any(|p| p.provider_id == limits.provider && p.model_id == model && p.free)
        {
            return Err("A bridge needs an explicitly free model, no inherited credentials and an approved protocol.".into());
        }
        let record = c
            .acp_agents
            .get(self.registration.as_deref().ok_or(DENIED)?)?
            .ok_or("Unknown bridge registration.")?;
        record.validate()?;
        let path = Path::new(&record.command);
        if !record.env_names.is_empty()
            || !path.is_absolute()
            || !path.canonicalize().map_err(db)?.starts_with("/usr/bin")
        {
            return Err(
                "Use a sandbox-visible system executable with no environment bindings.".into(),
            );
        }
        let mut digest = Sha256::new();
        digest.update(serde_json::to_vec(&record).map_err(db)?);
        let mut exe = std::fs::File::open(path).map_err(db)?;
        if !exe.metadata().map_err(db)?.is_file() {
            return Err(DENIED.into());
        }
        use std::io::Read;
        let mut buf = [0u8; 65536];
        loop {
            let n = exe.read(&mut buf).map_err(db)?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
        }
        let pin = digest
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Ok((record, pin))
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Task {
    id: String,
    project: String,
    card: String,
    variant: String,
    revision: String,
    actor: String,
    worker_pin: String,
    provider_pin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bridge_pin: Option<String>,
    contract: Value,
    snapshot: String,
    limits: Limits,
}

fn now() -> i64 {
    Utc::now().timestamp()
}

impl Task {
    fn billing(&self) -> Option<Billing> {
        self.limits.bridge.as_ref().and_then(|b| b.policy)
    }

    fn check_account(&self, conn: &Connection) -> Result<(), String> {
        if let Some(bridge) = &self.limits.bridge {
            bridge.validate_selection(&self.limits.scope)?;
            if let Some(account) = &bridge.account {
                let current = credentials::account_pin(
                    conn,
                    &self.project,
                    &self.actor,
                    &self.limits.provider,
                    &self.limits.scope,
                )?;
                if account != &current {
                    return Err("The approved bridge account changed.".into());
                }
            }
        }
        Ok(())
    }

    pub(super) fn allowed(&self, name: &str) -> bool {
        self.contract["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t == name))
    }

    fn check_network(&self, conn: &Connection) -> Result<(), String> {
        if (self.allowed("host_shell") || self.billing().is_some())
            && crate::board::Board::project_settings_in(conn, &self.project)
                .map_err(db)?
                .network_forbidden()
        {
            return Err("Project network policy forbids remote shells and live bridges.".into());
        }
        if self.allowed("internet") {
            if !self.allowed("shell") || !self.limits.acknowledge_open_egress {
                return Err("Open egress can bypass managed provider restrictions. Explicitly approve shell access and acknowledge_open_egress.".into());
            }
            let settings =
                crate::board::Board::project_settings_in(conn, &self.project).map_err(db)?;
            if settings.network_forbidden()
                || settings.sandbox.network != crate::sandbox::Network::Host
            {
                return Err("Project network policy forbids open egress.".into());
            }
        }
        Ok(())
    }
}

fn provider_pin(c: &Controller, id: &str) -> Result<String, String> {
    let p = c
        .providers
        .get(id)
        .map_err(|_| "Unavailable provider.")?
        .filter(|p| p.enabled)
        .ok_or("Provider disabled or missing.")?;
    let target = json!([p.id, p.model, p.protocol, p.kind, p.endpoint, p.headers]);
    Ok(Sha256::digest(target.to_string().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub(super) fn approve(
    c: &Controller,
    conn: &Connection,
    project: &str,
    exp: &Experiment,
    req: &Value,
) -> Result<Value, String> {
    let card = field(req, "card")?;
    let name = field(req, "variant")?;
    let variant = exp.variants.get(name).ok_or("Missing variant.")?;
    let revision = field(req, "revision")?;
    if variant
        .snapshots
        .last()
        .is_none_or(|s| s.revision != revision)
    {
        return Err("Stale variant.".into());
    }
    let contract = serde_json::to_value(
        exp.contract
            .as_ref()
            .ok_or("Approve a measurement contract first.")?,
    )
    .map_err(db)?;
    let limits: Limits = serde_json::from_value(req["limits"].clone()).map_err(db)?;
    if limits.provider.trim().is_empty()
        || !matches!(limits.scope.as_str(), "personal" | "project" | "none")
        || limits.turns == 0
        || limits.micros <= 0
        || limits.micros as u64 > contract["model_budget_micros"].as_u64().unwrap_or_default()
        || limits.deadline <= now()
        || limits.deadline > contract["deadline"].as_i64().unwrap_or_default()
        || !contract["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|v| v == "agent"))
    {
        return Err("Invalid agent limits or missing agent permission.".into());
    }
    let bridge_pin = limits
        .bridge
        .as_ref()
        .filter(|b| b.registration.is_some())
        .map(|bridge| {
            bridge
                .registration(c, &limits, field(&contract, "model")?)
                .map(|(_, pin)| pin)
        })
        .transpose()?;
    let task = Task {
        id: uuid::Uuid::new_v4().to_string(),
        project: project.into(),
        card: card.into(),
        variant: name.into(),
        revision: revision.into(),
        actor: variant.author.clone(),
        worker_pin: exp.worker_pin.clone().ok_or("No approved worker.")?,
        provider_pin: provider_pin(c, &limits.provider)?,
        bridge_pin,
        contract,
        snapshot: handbook::active(c, project)?,
        limits,
    };
    task.check_network(conn)?;
    task.check_account(conn)?;
    for (op, argv) in &task.limits.commands {
        if !matches!(op.as_str(), "build" | "test" | "profile")
            || !task.allowed(op)
            || argv
                .first()
                .is_none_or(|name| name.is_empty() || name.contains('/') || name.starts_with('-'))
            || argv.iter().any(|s| s.contains('\0'))
            || argv.iter().map(String::len).sum::<usize>() > 8192
        {
            return Err("Invalid scoped command.".into());
        }
        if argv[0].starts_with("loom-") {
            handbook::query(
                c,
                project,
                &json!({"op":"check_command","snapshot":task.snapshot,"argv":argv}),
            )?;
        }
    }
    let spec = serde_json::to_value(&task).map_err(db)?;
    conn.execute(
        "INSERT INTO experiment_agents(id,card,variant,actor,worker,spec,state,charge,heartbeat)
        VALUES(?1,?2,?3,?4,?5,?6,'approved',0,?7)",
        params![
            task.id,
            card,
            name,
            task.actor,
            field(&task.contract, "worker")?,
            spec.to_string(),
            now()
        ],
    )
    .map_err(db)?;
    Ok(spec)
}

/// The process that drives a task holds a lock on this file until the task is
/// settled, so a restart, a kill or a panic frees it.
fn driver_path(conn: &Connection, id: &str) -> Option<std::path::PathBuf> {
    let dir = Path::new(conn.path()?).parent()?;
    Some(dir.join("experiment-agents").join(format!("{id}.lock")))
}

fn driver_gone(conn: &Connection, id: &str) -> bool {
    let Some(path) = driver_path(conn, id) else {
        return false;
    };
    match std::fs::File::open(path) {
        Ok(file) => file.try_lock().is_ok(),
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
    }
}

pub(super) fn list(conn: &Connection, card: &str) -> Result<Vec<Value>, String> {
    let mut stmt=conn.prepare("SELECT spec,state,charge,turns,heartbeat,cancel,result FROM experiment_agents WHERE card=?1 ORDER BY rowid").map_err(db)?;
    let mut rows = stmt.query([card]).map_err(db)?;
    let mut tasks = Vec::new();
    while let Some(row) = rows.next().map_err(db)? {
        let mut task: Value =
            serde_json::from_str(&row.get::<_, String>(0).map_err(db)?).map_err(db)?;
        let state: String = row.get(1).map_err(db)?;
        let heartbeat: i64 = row.get(4).map_err(db)?;
        let id = task["id"].as_str().map(str::to_owned);
        let lost = heartbeat < now() - 60 || id.is_some_and(|id| driver_gone(conn, &id));
        task["state"] = json!(if state == "running" && lost {
            "unknown"
        } else {
            &state
        });
        task["reserved_or_spent_micros"] = json!(row.get::<_, i64>(2).map_err(db)?);
        if task["limits"]["bridge"].is_object() {
            task["cost_status"] = json!("unavailable");
        }
        task["turns"] = json!(row.get::<_, i64>(3).map_err(db)?);
        task["heartbeat"] = json!(heartbeat);
        task["cancel_requested"] = json!(row.get::<_, bool>(5).map_err(db)?);
        task["result"] = row
            .get::<_, Option<String>>(6)
            .map_err(db)?
            .map(|s| serde_json::from_str(&s))
            .transpose()
            .map_err(db)?
            .unwrap_or(Value::Null);
        tasks.push(task);
    }
    Ok(tasks)
}

#[cfg(target_os = "linux")]
pub(super) fn validate_host(
    c: &Controller,
    conn: &Connection,
    project: &str,
    grant: &Value,
) -> Result<(), String> {
    let worker = field(grant, "worker")?;
    let card = field(grant, "card")?;
    let workers = fleet::registry::load(&c.dir.join("experiments/fleet"))?;
    let host = workers
        .get(worker)
        .filter(|w| w.kind == fleet::registry::WorkerKind::Ssh)
        .and_then(|w| w.host.as_deref())
        .ok_or("Host shells require a pinned SSH worker.")?;
    let profile = fleet::transport::resolve_ssh_profile(&c.dir, host)?;
    if profile.user != field(grant, "account")? {
        return Err(DENIED.into());
    }
    let raw: String = conn
        .query_row(
            "SELECT spec FROM experiment_agents WHERE id=?1 AND card=?2
        AND worker=?3 AND actor=?4 AND state IN ('approved','running') AND cancel=0",
            params![
                field(grant, "task")?,
                card,
                worker,
                field(grant, "principal")?
            ],
            |r| r.get(0),
        )
        .map_err(|_| DENIED)?;
    let task: Task = serde_json::from_str(&raw).map_err(db)?;
    let exp = read(conn, project, card)?.ok_or(DENIED)?;
    if task.project != project
        || !task.allowed("host_shell")
        || grant["expires"].as_i64().ok_or(DENIED)? > task.limits.deadline
        || runs::worker_pin(c, conn, project, exp.contract.as_ref().ok_or(DENIED)?)?
            != task.worker_pin
    {
        return Err(DENIED.into());
    }
    Ok(())
}

pub(super) fn cancel(
    conn: &Connection,
    card: &str,
    actor: &Principal,
    id: &str,
) -> Result<Value, String> {
    let n=conn.execute("UPDATE experiment_agents SET cancel=1,state=CASE WHEN state='approved' THEN 'cancelled' ELSE state END
        WHERE id=?1 AND card=?2 AND (actor=?3 OR ?4) AND state IN ('running','approved')",
        params![id,card,actor.id,actor.role==Role::Owner]).map_err(db)?;
    if n != 1 {
        return Err(DENIED.into());
    }
    Ok(json!({"id":id,"cancel_requested":true}))
}

fn reserve(conn: &Connection, task: &Task) -> Result<(), String> {
    let cap = task.contract["model_budget_micros"]
        .as_i64()
        .ok_or("Invalid model budget.")?;
    let changed = conn
        .execute(
            "UPDATE experiment_agents SET state='running',charge=?1,heartbeat=?2
        WHERE id=?3 AND card=?4 AND state='approved' AND cancel=0 AND ?2<?5
        AND (SELECT coalesce(sum(charge),0) FROM experiment_agents WHERE card=?4)<=?6-?1
        AND NOT EXISTS(SELECT 1 FROM experiment_agents WHERE card=?4 AND
          (state='unknown' OR (state='running' AND heartbeat<?2-60)))",
            params![
                task.limits.micros,
                now(),
                task.id,
                task.card,
                task.limits.deadline,
                cap
            ],
        )
        .map_err(db)?;
    if changed != 1 {
        return Err("Agent task unavailable, expired, uncertain or over the shared budget.".into());
    }
    Ok(())
}

/// The owner can close an uncertain request after independent investigation.
/// Retain the full reservation as spent; never submit the original task again.
pub(super) fn reconcile(
    conn: &Connection,
    card: &str,
    actor: &Principal,
    request: &Value,
) -> Result<Value, String> {
    if actor.role != Role::Owner {
        return Err(DENIED.into());
    }
    let id = field(request, "id")?;
    let evidence = field(request, "evidence")?;
    if evidence.len() > 4096 {
        return Err("Reconciliation note too long.".into());
    }
    let detail = json!({"id":id,"state":"failed","reconciled_by":actor.id,"evidence":crate::traces::TraceStore::redact(evidence)});
    let n = conn
        .execute(
            "UPDATE experiment_agents SET state='failed',cancel=1,result=?3
        WHERE id=?1 AND card=?2 AND (state='unknown' OR (state='running' AND (?5 OR
        (heartbeat<?4-60 AND json_extract(spec,'$.limits.deadline')<?4))))",
            params![id, card, detail.to_string(), now(), driver_gone(conn, id)],
        )
        .map_err(db)?;
    if n != 1 {
        return Err("Only an unknown or expired, disconnected task can be reconciled.".into());
    }
    Ok(detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn model_reservations_are_shared_and_uncertain_calls_never_replay() {
        let db = Connection::open_in_memory().unwrap();
        runs::schema(&db).unwrap();
        let make = |id: &str, micros: i64| {
            db.execute("INSERT INTO experiment_agents(id,card,variant,actor,worker,spec,state,charge,heartbeat)
                VALUES(?1,'card',?1,'user','worker','{}','approved',0,0)",[id]).unwrap();
            Task {
                id: id.into(),
                card: "card".into(),
                variant: id.into(),
                project: "p".into(),
                actor: "user".into(),
                revision: "r".into(),
                snapshot: "s".into(),
                worker_pin: "w".into(),
                provider_pin: "local".into(),
                bridge_pin: None,
                contract: json!({"model_budget_micros":10}),
                limits: Limits {
                    acknowledge_open_egress: false,
                    bridge: None,
                    commands: BTreeMap::new(),
                    turns: 1,
                    micros,
                    deadline: now() + 100,
                    provider: "local".into(),
                    scope: "none".into(),
                },
            }
        };
        let first = make("a", 6);
        let second = make("b", 5);
        let last = make("c", 4);
        reserve(&db, &first).unwrap();
        assert!(reserve(&db, &first).is_err());
        assert!(reserve(&db, &second).is_err());
        db.execute(
            "UPDATE experiment_agents SET state='unknown' WHERE id='a'",
            [],
        )
        .unwrap();
        assert!(reserve(&db, &last).is_err());
        let mut actor = Principal {
            id: "operator".into(),
            name: "operator".into(),
            role: Role::Operator,
        };
        let note = json!({"id":"a","evidence":"Provider reports terminal failure."});
        assert!(reconcile(&db, "card", &actor, &note).is_err());
        actor.role = Role::Owner;
        reconcile(&db, "card", &actor, &note).unwrap();
        assert!(reconcile(&db, "card", &actor, &note).is_err());
        assert!(reserve(&db, &second).is_err());
        reserve(&db, &last).unwrap();
        assert!(reserve(&db, &first).is_err());
    }

    #[test]
    fn a_task_with_no_driver_can_be_reconciled_at_once() {
        let dir =
            crate::types::scratch_root().join(format!("agent-driver-{}", uuid::Uuid::new_v4()));
        let locks = dir.join("experiment-agents");
        std::fs::create_dir_all(&locks).unwrap();
        let db = Connection::open(dir.join("board.db")).unwrap();
        runs::schema(&db).unwrap();
        for id in ["a", "b"] {
            let spec = json!({"id":id,"limits":{"deadline":now() + 1000}}).to_string();
            db.execute("INSERT INTO experiment_agents(id,card,variant,actor,worker,spec,state,charge,heartbeat)
                VALUES(?1,'card',?1,'user','worker',?2,'running',5,?3)", params![id, spec, now()]).unwrap();
        }
        // "b" still has a driver; the driver of "a" is gone.
        let live = std::fs::File::create(locks.join("b.lock")).unwrap();
        live.try_lock().unwrap();
        let owner = Principal {
            id: "operator".into(),
            name: "operator".into(),
            role: Role::Owner,
        };
        let note = |id| json!({"id":id,"evidence":"Provider reports terminal failure."});
        assert_eq!(list(&db, "card").unwrap()[0]["state"], "unknown");
        assert_eq!(list(&db, "card").unwrap()[1]["state"], "running");
        assert!(reconcile(&db, "card", &owner, &note("b")).is_err());
        reconcile(&db, "card", &owner, &note("a")).unwrap();
        drop(live);
        reconcile(&db, "card", &owner, &note("b")).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
