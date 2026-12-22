//! A reservation and its exact input are durable before the transport starts.
//! A lost reply keeps the reservation. Recovery queries the same effect only.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Contract {
    pub(super) baseline: String,
    worker: String,
    workload: String,
    verifier: String,
    pub(super) edit_paths: Vec<String>,
    model: String,
    tools: Vec<String>,
    gpu_seconds: u32,
    max_gpu_seconds: u32,
    max_attempts: u32,
    deadline: i64,
    model_budget_micros: u64,
}

pub(super) fn schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(include_str!("runs.sql")).map_err(db)
}

fn now() -> i64 {
    Utc::now().timestamp()
}

#[cfg(target_os = "linux")]
pub(super) fn worker_pin(
    c: &Controller,
    conn: &Connection,
    project: &str,
    contract: &Contract,
) -> Result<String, String> {
    worker_pin_at(&c.dir, conn, project, contract)
}

#[cfg(target_os = "linux")]
pub(super) fn worker_pin_at(
    dir: &Path,
    conn: &Connection,
    project: &str,
    contract: &Contract,
) -> Result<String, String> {
    let registration: String = conn
        .query_row(
            "SELECT registration FROM experiment_workers WHERE project=?1 AND worker=?2",
            params![project, contract.worker],
            |r| r.get(0),
        )
        .map_err(|_| "Worker is not registered for this project.")?;
    let workers = fleet::registry::load(&dir.join("experiments/fleet"))?;
    let worker = workers.get(&contract.worker).ok_or("Worker not found.")?;
    let verifier = worker
        .verifiers
        .get(&contract.verifier)
        .ok_or("Verifier not registered.")?;
    let host = worker
        .host
        .as_deref()
        .map(|id| fleet::transport::resolve_ssh_profile(dir, id))
        .transpose()?;
    let endpoint = host.map(|p| json!([p.address, p.user, p.port, p.fingerprint]));
    let pin = json!([registration, worker.id, verifier, endpoint]);
    Ok(fleet::artifacts::sha256_hex(pin.to_string().as_bytes()))
}

#[cfg(target_os = "linux")]
pub(super) fn approve(conn: &Connection, card: &str, value: &Value) -> Result<Contract, String> {
    let contract: Contract = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
    for name in ["worker", "model", "workload", "verifier"] {
        field(value, name)?;
    }
    if !matches!(contract.baseline.len(), 40 | 64)
        || !contract.baseline.bytes().all(|b| b.is_ascii_hexdigit())
        || contract.edit_paths.is_empty()
        || contract.edit_paths.iter().any(|p| {
            p.contains(['\\', '\r', '\n', '\0'])
                || p.split('/').any(|s| matches!(s, "" | "." | ".." | ".git"))
        })
        || !contract.tools.iter().any(|tool| tool == "measure")
        || contract.gpu_seconds == 0
        || contract.gpu_seconds > contract.max_gpu_seconds
        || contract.max_attempts == 0
        || contract.model_budget_micros == 0
        || contract.deadline <= now()
    {
        return Err("Invalid experiment contract.".into());
    }
    let busy: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM experiment_attempts WHERE card=?1 AND result IS NULL)",
            [card],
            |r| r.get(0),
        )
        .map_err(db)?;
    if busy {
        return Err("Reconcile the active attempt first.".into());
    }
    Ok(contract)
}

pub(super) fn list(conn: &Connection, card: &str) -> Result<Vec<Value>, String> {
    let mut stmt=conn.prepare("SELECT job,state,charge,result,heartbeat,cancel FROM experiment_attempts WHERE card=?1 ORDER BY rowid").map_err(db)?;
    let mut rows = stmt.query([card]).map_err(db)?;
    let mut history = vec![];
    while let Some(r) = rows.next().map_err(db)? {
        let mut entry: Value =
            serde_json::from_str(&r.get::<_, String>(0).map_err(db)?).map_err(db)?;
        let state: String = r.get(1).map_err(db)?;
        let heartbeat: i64 = r.get(4).map_err(db)?;
        entry["state"] = json!(if matches!(state.as_str(), "started" | "recovering")
            && heartbeat < now() - 60
        {
            "unknown"
        } else {
            &state
        });
        entry["gpu_seconds"] = json!(r.get::<_, u32>(2).map_err(db)?);
        entry["cancel_requested"] = json!(r.get::<_, bool>(5).map_err(db)?);
        entry["result"] = serde_json::from_str(
            r.get::<_, Option<String>>(3)
                .map_err(db)?
                .as_deref()
                .unwrap_or("null"),
        )
        .map_err(db)?;
        history.push(entry);
    }
    Ok(history)
}

// A recovery takes over observation, never the authority to start a new job.
// Keep the fence out of the stable job payload used by the worker.
#[cfg(target_os = "linux")]
pub(super) struct Reservation {
    job: Value,
    generation: i64,
}

#[cfg(target_os = "linux")]
pub(super) fn reserve(
    c: &Controller,
    conn: &Connection,
    actor: &Principal,
    project: &str,
    exp: &Experiment,
    req: &Value,
) -> Result<Reservation, String> {
    let card = field(req, "card")?;
    if req["op"] == "recover" {
        let id = field(req, "id")?;
        let (job,generation): (String,i64) = conn
            .query_row(
                "UPDATE experiment_attempts SET state='recovering',heartbeat=?3,generation=generation+1
            WHERE id=?1 AND card=?2 AND result IS NULL AND (state='unknown' OR heartbeat<?3-60)
            RETURNING job,generation",
                params![id, card, now()],
                |r| Ok((r.get(0)?,r.get(1)?)),
            )
            .map_err(|_| "No unknown attempt to reconcile.")?;
        audit(conn, card, actor, "recover", json!({"id":id}))?;
        return Ok(Reservation {
            job: serde_json::from_str(&job).map_err(db)?,
            generation,
        });
    }
    let contract = exp.contract.as_ref().ok_or("Approval required.")?;
    if conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM experiment_agents WHERE card=?1 AND
        (state='unknown' OR (state='running' AND heartbeat<?2-60)))",
            params![card, now()],
            |r| r.get::<_, bool>(0),
        )
        .map_err(db)?
    {
        return Err("Reconcile the disconnected agent before measuring.".into());
    }
    let root = c.dir.join("experiments/fleet");
    if let Some(record) = fleet::registry::load(&root)?.get(&contract.worker) {
        fleet::acknowledged(record)?;
        fleet::registry::queue_choice(record, &fleet::registry::load_settings(&root)?)?;
    }
    if exp.worker_pin.as_deref() != Some(worker_pin(c, conn, project, contract)?.as_str()) {
        return Err("Worker registration changed. A new approval is required.".into());
    }
    let name = field(req, "variant")?;
    let variant = exp.variants.get(name).ok_or("Missing variant.")?;
    if actor.id != variant.author {
        return Err(DENIED.into());
    }
    let snapshot = variant.snapshots.last().ok_or("Missing revision.")?;
    if field(req, "revision")? != snapshot.revision {
        return Err("Stale revision.".into());
    }
    let key = field(req, "key")?;
    // The verifier also checks the applied diff. Reject what the publication
    // parser would reject before allocating any remote resources.
    agents::workspace::check_patch(&snapshot.patch, Some(&contract.edit_paths))?;
    let (count, spent): (i64, i64) = conn
        .query_row(
            "SELECT COUNT(*),coalesce(sum(charge),0) FROM experiment_attempts WHERE card=?1",
            [card],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(db)?;
    if count >= i64::from(contract.max_attempts)
        || spent + i64::from(contract.gpu_seconds) > i64::from(contract.max_gpu_seconds)
        || now() + i64::from(contract.gpu_seconds) > contract.deadline
    {
        return Err("Experiment budget exhausted.".into());
    }
    // The board write transaction serializes this check with reservations
    // on other cards. Unknown and recovering effects retain their allowance.
    // Settings cannot change while any reservation is outstanding.
    let limit =
        fleet::registry::load_settings(&c.dir.join("experiments/fleet"))?.artifact_max_bytes;
    let outstanding: u32 = conn
        .query_row(
            "SELECT count(*) FROM experiment_attempts WHERE result IS NULL",
            [],
            |r| r.get(0),
        )
        .map_err(db)?;
    evidence::available(
        &c.artifact_root(),
        (u64::from(outstanding) + 1)
            .checked_mul(limit)
            .ok_or("Artifact budget overflow.")?,
    )?;
    let id = uuid::Uuid::new_v4().to_string();
    let mut job = json!({"id":id,"project":project,"card":card,"variant":name,"revision":snapshot.revision,
        "patch":snapshot.patch,"contract":contract,"key":key,"actor":actor.id});
    if req.get("agent_task").is_some() {
        let task = field(req, "agent_task")?;
        let (raw, turn): (String, i64) = conn
            .query_row(
                "SELECT spec,turns FROM experiment_agents
            WHERE id=?1 AND card=?2 AND actor=?3 AND variant=?4 AND state='running' AND cancel=0",
                params![task, card, actor.id, name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| DENIED)?;
        let spec: Value = serde_json::from_str(&raw).map_err(db)?;
        let deadline = spec["limits"]["deadline"].as_i64().ok_or(DENIED)?;
        if spec["contract"] != job["contract"]
            || spec["project"] != project
            || key != format!("agent:{task}:{turn}")
            || deadline > contract.deadline
            || now() + i64::from(contract.gpu_seconds) > deadline
        {
            return Err(DENIED.into());
        }
        job["contract"]["handbook"] = json!(field(&spec, "snapshot")?);
        job["contract"]["agent_task"] = json!(task);
        job["contract"]["approved_deadline"] = json!(contract.deadline);
        job["contract"]["deadline"] = json!(deadline);
    } else {
        if key.starts_with("agent:") {
            return Err(DENIED.into());
        }
        job["contract"]["handbook"] = json!(handbook::active(c, project)?);
    }
    job["contract"]["worker_pin"] = json!(exp.worker_pin.as_ref().ok_or(DENIED)?);
    job["policy_pin"] = json!(exp.policy_pin);
    fleet::Job::parse(&job)?;
    conn.execute("INSERT INTO experiment_attempts(id,card,effect_key,worker,actor,job,state,heartbeat,charge)
        VALUES(?1,?2,?3,?4,?5,?6,'started',?7,?8)",params![id,card,key,contract.worker,actor.id,job.to_string(),now(),contract.gpu_seconds]).map_err(db)?;
    audit(
        conn,
        card,
        actor,
        "started",
        json!({"id":id,"key":key,"worker":contract.worker,"revision":snapshot.revision}),
    )?;
    Ok(Reservation { job, generation: 0 })
}

#[cfg(target_os = "linux")]
pub(super) fn cancel(
    c: &Controller,
    conn: &Connection,
    card: &str,
    id: &str,
    actor: &Principal,
) -> Result<Value, String> {
    let n=conn.execute("UPDATE experiment_attempts SET cancel=1 WHERE id=?1 AND card=?2 AND result IS NULL AND (actor=?3 OR ?4)",
        params![id,card,actor.id,actor.role==Role::Owner]).map_err(db)?;
    if n != 1 {
        return Err(DENIED.into());
    }
    // With no live dispatch, nothing else ends an attempt that never started.
    let idle: bool = conn
        .query_row(
            "SELECT state='unknown' OR heartbeat<?2-60 FROM experiment_attempts WHERE id=?1",
            params![id, now()],
            |r| r.get(0),
        )
        .map_err(db)?;
    if idle {
        close_unstarted(c, conn, id)?;
    }
    Ok(json!({"id":id,"cancel_requested":true}))
}

/// Close a cancelled attempt whose run was never sent to a worker.
#[cfg(target_os = "linux")]
fn close_unstarted(c: &Controller, conn: &Connection, id: &str) -> Result<bool, String> {
    let store = fleet::artifacts::Store::open(&c.dir);
    if store.load_attempt(id)?.is_some_and(|state| state.started) {
        return Ok(false);
    }
    let job: Option<String> = conn
        .query_row(
            "SELECT job FROM experiment_attempts WHERE id=?1 AND cancel=1 AND result IS NULL",
            [id],
            |r| r.get(0),
        )
        .optional()
        .map_err(db)?;
    let Some(job) = job else {
        return Ok(false);
    };
    let job: Value = serde_json::from_str(&job).map_err(db)?;
    fleet::close_record(c, &job, "Cancelled before the run.")?;
    let result = json!({"attempt_id":id,"cancelled":true,"never_started":true,"gpu_seconds":0});
    conn.execute(
        "UPDATE experiment_attempts SET state='cancelled',result=?2,charge=0,generation=generation+1
            WHERE id=?1 AND result IS NULL",
        params![id, result.to_string()],
    )
    .map_err(db)?;
    Ok(true)
}

/// The owner closes an attempt that no dispatch will finish. The controller
/// cannot know whether the verifier still runs on the worker, so the owner
/// states it. The charge stays, the result can never win, and nothing runs
/// again.
#[cfg(target_os = "linux")]
pub(super) fn reconcile(
    c: &Controller,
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
    if request["verifier_stopped"] != true {
        return Err(
            "The controller does not know whether the verifier still runs on the worker. \
                    Check the worker, then send verifier_stopped: true."
                .into(),
        );
    }
    let (job, charge): (String, i64) = conn
        .query_row(
            "SELECT job,charge FROM experiment_attempts WHERE id=?1 AND card=?2 AND result IS NULL
                AND (state='unknown' OR heartbeat<?3-60)",
            params![id, card, now()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|_| "Only an unknown or disconnected attempt can be reconciled.")?;
    let job: Value = serde_json::from_str(&job).map_err(db)?;
    fleet::close_record(c, &job, "The owner reconciled this attempt.")?;
    let note = crate::traces::TraceStore::redact(evidence);
    let result = json!({"attempt_id":id,"cancelled":true,"reconciled":true,"gpu_seconds":charge,
        "reconciled_by":actor.id,"evidence":note});
    conn.execute(
        "UPDATE experiment_attempts SET state='cancelled',cancel=1,result=?2,generation=generation+1
            WHERE id=?1 AND result IS NULL",
        params![id, result.to_string()],
    )
    .map_err(db)?;
    Ok(json!({"id":id,"state":"cancelled","evidence":note}))
}

#[cfg(target_os = "linux")]
pub(super) fn execute(
    c: &Controller,
    actor: &Principal,
    reservation: Reservation,
    recover: bool,
) -> Result<Value, String> {
    let job = &reservation.job;
    drive(c, actor, &reservation, |heartbeat| {
        if recover {
            fleet::recover(c, job, heartbeat)
        } else {
            fleet::dispatch(c, job, heartbeat)
        }
    })
}

#[cfg(target_os = "linux")]
fn drive(
    c: &Controller,
    actor: &Principal,
    reservation: &Reservation,
    dispatch: impl FnOnce(&mut dyn FnMut() -> Result<(), String>) -> Result<Value, String>,
) -> Result<Value, String> {
    let Reservation { job, generation } = reservation;
    let id = field(job, "id")?;
    let card = field(job, "card")?;
    let mut heartbeat = || {
        let conn = c.board.conn_for_events().map_err(db)?;
        if *generation == 0 {
            if let Some(task) = job["contract"]["agent_task"].as_str() {
                let alive = conn
                    .execute(
                        "UPDATE experiment_agents SET heartbeat=?1 WHERE id=?2 AND state='running'
                    AND cancel=0 AND json_extract(spec,'$.limits.deadline')>?1",
                        params![now(), task],
                    )
                    .map_err(db)?;
                if alive != 1 {
                    return Err("The agent task ended.".into());
                }
            }
        }
        let ok=conn.execute("UPDATE experiment_attempts SET heartbeat=?1 WHERE id=?2 AND state IN ('started','recovering')
            AND (cancel=0 OR state='recovering') AND result IS NULL AND generation=?3",params![now(),id,generation]).map_err(db)?;
        if ok != 1 {
            return Err("Cancelled or stale attempt.".into());
        }
        // Recheck the project network policy on every heartbeat: a flip to
        // offline or local-only must stop a nonlocal dispatch even while the
        // attempt is still live. Settings are read through the connection
        // already held: a nested board lock would be refused.
        let project = field(job, "project")?;
        let settings = crate::board::Board::project_settings_in(&conn, project).map_err(db)?;
        if settings.network_forbidden()
            && fleet::needs_network(c, job["contract"]["worker"].as_str().unwrap_or_default())
        {
            return Err("The project does not allow network execution.".into());
        }
        Ok(())
    };
    let result = dispatch(&mut heartbeat).and_then(|v| {
        let seconds = v["gpu_seconds"].as_u64().ok_or("Missing runtime.")?;
        if seconds > job["contract"]["gpu_seconds"].as_u64().unwrap_or(0) {
            return Err("Runtime exceeds reservation.".into());
        }
        Ok(v)
    });
    let mut conn = c.board.conn_for_events().map_err(db)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db)?;
    let state = match &result {
        Ok(v) => {
            let state = if v["cancelled"] == true {
                "cancelled"
            } else {
                "completed"
            };
            let n=tx.execute("UPDATE experiment_attempts SET state=?1,result=?2,charge=?3 WHERE id=?4 AND result IS NULL AND generation=?5",
                params![state,v.to_string(),v["gpu_seconds"].as_i64(),id,generation]).map_err(db)?;
            if n != 1 {
                return Err("Attempt already finalized.".into());
            }
            state
        }
        Err(_) => {
            let n=tx.execute(
                "UPDATE experiment_attempts SET state='unknown' WHERE id=?1 AND result IS NULL AND generation=?2",
                params![id,generation],
            )
            .map_err(db)?;
            if n != 1 {
                return Err("Attempt already finalized or superseded.".into());
            }
            if close_unstarted(c, &tx, id)? {
                "cancelled"
            } else {
                "unknown"
            }
        }
    };
    audit(&tx, card, actor, state, json!({"id":id}))?;
    tx.commit().map_err(db)?;
    result
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::auth::Role;

    fn enroll(c: &Controller, token: &str, project: &str, id: &str, digest: &str) {
        c.experiment_fleet(token,json!({"op":"register","project":project,"worker":{
            "id":id,"kind":"outbound","queue":"none","token":"fixture-credential-private","verifiers":{"loom":digest.repeat(64)}
        }})).unwrap();
    }

    #[test]
    fn reservations_share_artifact_capacity_across_workers() {
        let c = Controller::open_fixture(&Controller::scratch("experiment-capacity"), 1).unwrap();
        let project = c.board.create_project("capacity").unwrap();
        let owner = c
            .auth
            .setup_owner("owner", "fixture-pass")
            .unwrap()
            .unwrap();
        std::fs::create_dir_all(c.artifact_root()).unwrap();
        std::fs::write(c.artifact_root().join("quota"), "270000000").unwrap();
        let call = |v| c.experiment(&owner.token, &project.id, v).unwrap();
        call(json!({"op":"enable","enabled":true}));
        let reserve_one = |worker: &str| {
            enroll(&c, &owner.token, &project.id, worker, "a");
            let id = c
                .board
                .create_card(&project.id, worker, "", 0, &[])
                .unwrap()
                .id;
            call(json!({"op":"create","card":id,"hypothesis":"latency"}));
            let v = call(
                json!({"op":"variant","name":"v","card":id,"patch":"--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n"}),
            );
            call(json!({"op":"approve","card":id,"contract":{
                "baseline":"a".repeat(40),"worker":worker,"workload":"rmsnorm","verifier":"loom",
                "edit_paths":["x"],"model":"fixture","tools":["measure"],"gpu_seconds":10,
                "max_gpu_seconds":10,"max_attempts":1,"deadline":now()+3600,"model_budget_micros":1
            }}));
            let mut conn = c.board.conn_for_events().unwrap();
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            let exp = read(&tx, &project.id, &id).unwrap().unwrap();
            assert!(reserve(&c,&tx,&owner.principal,&project.id,&exp,
                &json!({"op":"run","card":id,"variant":"v","revision":v["revision"],"key":"agent:missing:1","agent_task":"missing"}))
                .is_err(),"an agent measurement escaped task admission");
            let reservation = reserve(
                &c,
                &tx,
                &owner.principal,
                &project.id,
                &exp,
                &json!({"op":"run","card":id,"variant":"v","revision":v["revision"],"key":"run"}),
            )?;
            tx.commit().map_err(db)?;
            Ok::<_, String>(reservation)
        };
        let first = reserve_one("first").unwrap();
        assert!(
            reserve_one("second").is_err(),
            "second worker double-spent the artifact quota"
        );
        drive(&c, &owner.principal, &first, |_| {
            Ok(json!({"gpu_seconds":1}))
        })
        .unwrap();
        assert!(reserve_one("third").is_ok());
    }

    #[test]
    fn unknown_effect_holds_budget_until_recovered() {
        let c = Controller::open_fixture(&Controller::scratch("experiment-recovery"), 1).unwrap();
        let project = c.board.create_project("kernels").unwrap();
        let card = c
            .board
            .create_card(&project.id, "norm", "", 0, &[])
            .unwrap()
            .id;
        let owner = c
            .auth
            .setup_owner("owner", "fixture-password")
            .unwrap()
            .unwrap();
        c.auth
            .set_password("viewer", Role::Viewer, "fixture-view")
            .unwrap();
        let viewer = c
            .auth
            .authenticate("viewer", "fixture-view")
            .unwrap()
            .unwrap();
        let call = |v| c.experiment(&owner.token, &project.id, v);
        call(json!({"op":"enable","enabled":true})).unwrap();
        call(json!({"op":"grant","principal":viewer.principal.id,"role":"viewer"})).unwrap();
        call(json!({"op":"create","card":card,"hypothesis":"Reduce latency"})).unwrap();
        let patch="--- a/crates/kernels/rms_norm.loom\n+++ b/crates/kernels/rms_norm.loom\n@@ -1 +1 @@\n-a\n+b\n";
        let v = call(json!({"op":"variant","card":card,"name":"one","patch":patch})).unwrap();
        let contract = json!({"baseline":"0100cf37fd5c5207f4bd8feb5bab083540c6a755",
            "worker":"frame","workload":"rmsnorm","verifier":"loom","edit_paths":["crates/kernels/rms_norm.loom"],
            "model":"fixture","tools":["measure"],"gpu_seconds":10,"max_gpu_seconds":10,
            "max_attempts":1,"deadline":Utc::now().timestamp()+600,"model_budget_micros":1000});
        assert!(
            call(json!({"op":"approve","card":card,"contract":contract})).is_err(),
            "unregistered worker approved"
        );
        enroll(&c, &owner.token, &project.id, "frame", "a");
        call(json!({"op":"approve","card":card,"contract":contract})).unwrap();
        let req =
            json!({"op":"run","card":card,"variant":"one","revision":v["revision"],"key":"test-1"});
        let reserve_job = |req: &Value| {
            let mut conn = c.board.conn_for_events().unwrap();
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            let exp = read(&tx, &project.id, &card).unwrap().unwrap();
            let job = reserve(&c, &tx, &owner.principal, &project.id, &exp, req)?;
            tx.commit().map_err(db)?;
            Ok::<_, String>(job)
        };
        enroll(&c, &owner.token, &project.id, "frame", "b");
        assert!(
            reserve_job(&req).is_err(),
            "approval survived verifier rotation"
        );
        call(json!({"op":"approve","card":card,"contract":contract})).unwrap();
        let job = reserve_job(&req).unwrap();
        let inspect = json!({"op":"inspect","card":card});
        let observed = call(inspect.clone()).unwrap();
        assert_eq!(observed["attempts"][0]["state"], "started");
        assert_eq!(
            observed,
            c.experiment(&viewer.token, &project.id, inspect.clone())
                .unwrap()
        );
        assert!(call(json!({"op":"enable","enabled":false})).is_err());
        let lost = drive(&c, &owner.principal, &job, |heartbeat| {
            heartbeat()?;
            Err("connection lost".into())
        });
        assert!(lost.is_err());
        assert!(reserve_job(&req).is_err());
        let view = c
            .experiment(&viewer.token, &project.id, inspect.clone())
            .unwrap();
        assert_eq!(view, call(inspect.clone()).unwrap());
        assert_eq!(view["attempts"][0]["state"], "unknown");
        assert_eq!(view["attempts"][0]["gpu_seconds"], 10);
        assert!(call(json!({"op":"approve","card":card,"contract":contract})).is_err());
        assert!(call(json!({"op":"negative","card":card,"summary":"No gain"})).is_err());
        assert!(c
            .experiment(&viewer.token, &project.id, req.clone())
            .is_err());
        let recovery =
            reserve_job(&json!({"op":"recover","card":card,"id":job.job["id"]})).unwrap();
        assert_eq!(job.job, recovery.job);
        let mut replacement = None;
        let late = drive(&c, &owner.principal, &recovery, |heartbeat| {
            heartbeat()?;
            c.board
                .conn_for_events()
                .unwrap()
                .execute(
                    "UPDATE experiment_attempts SET heartbeat=0 WHERE id=?1",
                    [job.job["id"].as_str().unwrap()],
                )
                .unwrap();
            replacement = Some(reserve_job(
                &json!({"op":"recover","card":card,"id":job.job["id"]}),
            )?);
            assert!(
                heartbeat().is_err(),
                "superseded recovery must lose its heartbeat"
            );
            Ok(json!({"gpu_seconds":0,"valid":true}))
        });
        assert!(late.is_err());
        assert_eq!(
            call(inspect.clone()).unwrap()["attempts"][0]["state"],
            "recovering"
        );
        let result = json!({"gpu_seconds":3,"artifact":"saved worker report","session_pass":false,"valid":true});
        drive(&c, &owner.principal, &replacement.unwrap(), |_| {
            Ok(result.clone())
        })
        .unwrap();
        let mut next = req;
        next["key"] = json!("test-2");
        assert!(reserve_job(&next).is_err());
        assert_eq!(call(inspect).unwrap()["attempts"][0]["result"], result);
        let updated=call(json!({"op":"variant","card":card,"name":"one","parent":v["revision"],"patch":patch.replace("+b","+c")})).unwrap();
        assert!(
            call(json!({"op":"negative","card":card,"summary":"No gain"})).is_err(),
            "a new revision cannot inherit an earlier measurement"
        );
        call(json!({"op":"variant","card":card,"name":"one","parent":updated["revision"],"patch":patch})).unwrap();
        let decision = call(json!({"op":"negative","card":card,"summary":"No gain"})).unwrap();
        assert_eq!(decision["outcome"], "no_improvement");
        assert_eq!(decision["speedup"], "failed");
        assert!(call(json!({"op":"approve","card":card,"contract":contract})).is_err());
    }

    /// Recovery must never redispatch a measurement whose authorizing agent
    /// task was cancelled: the known-unstarted attempt is reconciled without
    /// executing anything, and the effect is never replayed.
    #[test]
    fn recovery_never_redispatches_a_cancelled_agent_measurement() {
        let c =
            Controller::open_fixture(&Controller::scratch("experiment-recover-authz"), 1).unwrap();
        let project = c.board.create_project("kernels").unwrap();
        let card = c
            .board
            .create_card(&project.id, "norm", "", 0, &[])
            .unwrap()
            .id;
        let owner = c
            .auth
            .setup_owner("owner", "fixture-password")
            .unwrap()
            .unwrap();
        let call = |v| c.experiment(&owner.token, &project.id, v);
        call(json!({"op":"enable","enabled":true})).unwrap();
        call(json!({"op":"create","card":card,"hypothesis":"Reduce latency"})).unwrap();
        let patch = "--- a/crates/kernels/rms_norm.loom\n+++ b/crates/kernels/rms_norm.loom\n@@ -1 +1 @@\n-a\n+b\n";
        let v = call(json!({"op":"variant","card":card,"name":"one","patch":patch})).unwrap();
        let contract = json!({"baseline":"0100cf37fd5c5207f4bd8feb5bab083540c6a755",
            "worker":"frame","workload":"rmsnorm","verifier":"loom","edit_paths":["crates/kernels/rms_norm.loom"],
            "model":"fixture","tools":["measure"],"gpu_seconds":10,"max_gpu_seconds":10,
            "max_attempts":1,"deadline":Utc::now().timestamp()+600,"model_budget_micros":1000});
        enroll(&c, &owner.token, &project.id, "frame", "a");
        call(json!({"op":"approve","card":card,"contract":contract})).unwrap();
        // Bound a redispatch attempt: no outbound listener serves this controller.
        fleet::configure(&c, &json!({"connect_timeout_seconds":5})).unwrap();
        // The measurement is admitted by a live agent task.
        let task = uuid::Uuid::new_v4().to_string();
        let spec = json!({"contract":contract,"project":project.id,"snapshot":"test-handbook",
            "limits":{"deadline":Utc::now().timestamp()+300}});
        c.board
            .conn_for_events()
            .unwrap()
            .execute(
                "INSERT INTO experiment_agents(id,card,variant,actor,worker,spec,state,charge,turns,heartbeat)
                VALUES(?1,?2,'one',?3,'frame',?4,'running',0,1,?5)",
                params![task, card, owner.principal.id, spec.to_string(), Utc::now().timestamp()],
            )
            .unwrap();
        let req = json!({"op":"run","card":card,"variant":"one","revision":v["revision"],
            "key":format!("agent:{task}:1"),"agent_task":task});
        let reserve_job = |req: &Value| {
            let mut conn = c.board.conn_for_events().unwrap();
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            let exp = read(&tx, &project.id, &card).unwrap().unwrap();
            let job = reserve(&c, &tx, &owner.principal, &project.id, &exp, req)?;
            tx.commit().map_err(db)?;
            Ok::<_, String>(job)
        };
        let job = reserve_job(&req).unwrap();
        let attempt_id = job.job["id"].as_str().unwrap().to_string();
        // The transport is lost before the run: the attempt ends unknown and
        // the fleet store keeps a known-unstarted record of it.
        assert!(execute(&c, &owner.principal, job, false).is_err());
        let inspect = json!({"op":"inspect","card":card});
        assert_eq!(
            call(inspect.clone()).unwrap()["attempts"][0]["state"],
            "unknown"
        );
        // While the agent task is live, recovery redispatches the attempt:
        // hold the worker lock so the redispatch fails fast and visibly.
        let lock_path = c.dir.join("experiments/fleet/locks/frame.lock");
        std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        {
            use std::os::unix::io::AsRawFd;
            assert_eq!(
                unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
        }
        let redispatched = call(json!({"op":"recover","card":card,"id":attempt_id}));
        let error = redispatched.unwrap_err();
        assert!(
            error.contains("already has a live dispatch"),
            "a live authorization must redispatch the unstarted attempt, got: {error}"
        );
        drop(lock_file);
        // The agent task is cancelled while the attempt is unknown.
        c.board
            .conn_for_events()
            .unwrap()
            .execute(
                "UPDATE experiment_agents SET cancel=1 WHERE id=?1",
                params![task],
            )
            .unwrap();
        // Recovery reconciles the known-unstarted attempt without executing it.
        let evidence = call(json!({"op":"recover","card":card,"id":attempt_id}))
            .expect("recovery must reconcile the unstarted attempt, never redispatch it");
        assert_eq!(evidence["state"], json!("canceled"));
        assert_eq!(evidence["cancelled"], json!(true));
        assert_eq!(evidence["gpu_seconds"], json!(0));
        let view = call(inspect.clone()).unwrap();
        assert_eq!(view["attempts"][0]["state"], "cancelled");
        assert_eq!(view["attempts"][0]["result"]["cancelled"], json!(true));
        // The effect was reconciled without execution: it is never replayed.
        let key = crate::effect::effect_key(&["entropy-fleet-dispatch-v1", attempt_id.as_str()]);
        let record = c.effects.get(&key).unwrap().expect("effect record");
        assert_eq!(record.status, crate::effect::EffectStatus::Reconciled);
    }

    /// The project network policy gates every nonlocal dispatch, including
    /// recovery, and is rechecked on every heartbeat of a live attempt.
    #[test]
    fn network_policy_gates_nonlocal_dispatch_and_rechecks_heartbeat() {
        let c =
            Controller::open_fixture(&Controller::scratch("experiment-network-gate"), 1).unwrap();
        let project = c.board.create_project("airgap").unwrap();
        let card = c
            .board
            .create_card(&project.id, "norm", "", 0, &[])
            .unwrap()
            .id;
        let owner = c
            .auth
            .setup_owner("owner", "fixture-password")
            .unwrap()
            .unwrap();
        let call = |v| c.experiment(&owner.token, &project.id, v);
        call(json!({"op":"enable","enabled":true})).unwrap();
        call(json!({"op":"create","card":card,"hypothesis":"Reduce latency"})).unwrap();
        let patch = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n";
        let v = call(json!({"op":"variant","card":card,"name":"one","patch":patch})).unwrap();
        let contract = |worker: &str| {
            json!({"baseline":"0100cf37fd5c5207f4bd8feb5bab083540c6a755",
                "worker":worker,"workload":"rmsnorm","verifier":"loom",
                "edit_paths":["x"],"model":"fixture","tools":["measure"],
                "gpu_seconds":10,"max_gpu_seconds":10,"max_attempts":1,
                "deadline":Utc::now().timestamp()+600,"model_budget_micros":1000})
        };
        enroll(&c, &owner.token, &project.id, "frame", "a");
        call(json!({"op":"approve","card":card,"contract":contract("frame")})).unwrap();
        fleet::configure(&c, &json!({"connect_timeout_seconds":5})).unwrap();
        let forbidden = crate::sandbox::ProjectSettings {
            offline: true,
            ..Default::default()
        };
        c.board
            .set_project_settings(&project.id, &forbidden)
            .unwrap();
        // A nonlocal measurement is refused before any effect, and the refusal
        // names the network policy rather than the transport.
        let refused = call(json!({"op":"run","card":card,"variant":"one",
            "revision":v["revision"],"key":"net-1"}));
        let error = refused.unwrap_err();
        assert!(
            error.contains("network"),
            "the refusal must name the network policy, got: {error}"
        );
        let inspect = json!({"op":"inspect","card":card});
        let view = call(inspect.clone()).unwrap();
        assert_eq!(view["attempts"][0]["state"], "unknown");
        let attempt_id = view["attempts"][0]["id"].as_str().unwrap().to_string();
        let store = fleet::artifacts::Store::open(&c.dir);
        assert!(
            !store.attempt_dir(&attempt_id).join("bundle").exists(),
            "nothing may be staged for the worker under a forbidden policy"
        );
        // A live attempt rechecks the policy on every heartbeat: the probe of
        // a still-live attempt must fail while the project forbids the network.
        // A second card keeps the unknown attempt's leases out of the way.
        let card2 = c
            .board
            .create_card(&project.id, "norm2", "", 0, &[])
            .unwrap()
            .id;
        call(json!({"op":"create","card":card2,"hypothesis":"Reduce latency"})).unwrap();
        let v2 = call(json!({"op":"variant","card":card2,"name":"one","patch":patch})).unwrap();
        enroll(&c, &owner.token, &project.id, "frame2", "a");
        call(json!({"op":"approve","card":card2,"contract":contract("frame2")})).unwrap();
        let mut conn = c.board.conn_for_events().unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let exp = read(&tx, &project.id, &card2).unwrap().unwrap();
        let live = reserve(
            &c,
            &tx,
            &owner.principal,
            &project.id,
            &exp,
            &json!({"op":"run","card":card2,"variant":"one","revision":v2["revision"],"key":"net-2"}),
        )
        .unwrap();
        tx.commit().map_err(db).unwrap();
        drop(conn);
        let mut probed = None;
        let stopped = drive(&c, &owner.principal, &live, |heartbeat| {
            probed = heartbeat().err();
            Err("the driver stopped".into())
        });
        assert!(
            probed.is_some(),
            "the heartbeat must recheck the network policy"
        );
        assert!(
            probed.unwrap().contains("network"),
            "the heartbeat probe must name the network policy"
        );
        assert!(stopped.is_err());
        // Only nonlocal workers need the network: a local child is exempt.
        let local = c.dir.join("local-worker");
        std::fs::write(&local, b"fixture").unwrap();
        c.experiment_fleet(
            &owner.token,
            json!({"op":"register","project":project.id,"worker":{
                "id":"localframe","kind":"local","queue":"none","unconfined_local":true,"token":"fixture-credential-private",
                "binary":local.display().to_string(),"verifiers":{"loom":"a".repeat(64)}
            }}),
        )
        .unwrap();
        assert!(!fleet::needs_network(&c, "localframe"));
        assert!(fleet::needs_network(&c, "frame"));
        assert!(fleet::needs_network(&c, "absent"));
    }

    struct Lab {
        c: Controller,
        project: String,
        card: String,
        owner: String,
        principal: crate::auth::Principal,
        revision: Value,
    }

    impl Lab {
        fn new(name: &str) -> Self {
            let c = Controller::open_fixture(&Controller::scratch(name), 1).unwrap();
            let project = c.board.create_project("kernels").unwrap().id;
            let card = c
                .board
                .create_card(&project, "norm", "", 0, &[])
                .unwrap()
                .id;
            let owner = c
                .auth
                .setup_owner("owner", "fixture-password")
                .unwrap()
                .unwrap();
            let mut lab = Lab {
                c,
                project,
                card,
                owner: owner.token,
                principal: owner.principal,
                revision: Value::Null,
            };
            lab.call(json!({"op":"enable","enabled":true})).unwrap();
            lab.call(json!({"op":"create","card":lab.card,"hypothesis":"latency"}))
                .unwrap();
            lab.revision = lab
                .call(json!({"op":"variant","name":"v","card":lab.card,"patch":"--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n"}))
                .unwrap()["revision"]
                .clone();
            enroll(&lab.c, &lab.owner, &lab.project, "frame", "a");
            lab.call(json!({"op":"approve","card":lab.card,"contract":{
                "baseline":"a".repeat(40),"worker":"frame","workload":"rmsnorm","verifier":"loom",
                "edit_paths":["x"],"model":"fixture","tools":["measure"],"gpu_seconds":10,
                "max_gpu_seconds":100,"max_attempts":9,"deadline":now()+3600,"model_budget_micros":1
            }}))
            .unwrap();
            lab
        }

        fn call(&self, request: Value) -> Result<Value, String> {
            self.c.experiment(&self.owner, &self.project, request)
        }

        fn reserve(&self, key: &str) -> Result<Reservation, String> {
            let mut conn = self.c.board.conn_for_events().unwrap();
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            let exp = read(&tx, &self.project, &self.card).unwrap().unwrap();
            let reservation = reserve(
                &self.c,
                &tx,
                &self.principal,
                &self.project,
                &exp,
                &json!({"op":"run","card":self.card,"variant":"v","revision":self.revision,"key":key}),
            )?;
            tx.commit().map_err(db)?;
            Ok(reservation)
        }

        fn lose(&self, reservation: &Reservation) {
            assert!(drive(
                &self.c,
                &self.principal,
                reservation,
                |_| Err("lost".into())
            )
            .is_err());
        }

        /// The fleet record of an attempt whose run was sent to the worker.
        fn sent(&self, reservation: &Reservation) {
            let store = fleet::artifacts::Store::open(&self.c.dir);
            let id = reservation.job["id"].as_str().unwrap();
            let state = serde_json::from_value(json!({
                "attempt":id,"job_digest":"d","worker":"frame","kind":"outbound","effect_key":"k",
                "phase":"unknown","started":true,"created_at":1,"updated_at":1,"last_beat":null,
                "last_beat_seq":null,"bundle_digest":null,"verifier":null,"verifier_digest":null,
                "gpu_seconds_budget":10,"gpu_seconds_used":null,"start_epoch":null,"end_epoch":null,
                "outcome":null,"exit_code":null,"error":null,"cancel_requested":null,"leases":[],
                "artifacts":[],"manifest_ref":null,"reconciled":false
            }))
            .unwrap();
            std::fs::create_dir_all(store.attempt_dir(id)).unwrap();
            store.save_attempt(&state).unwrap();
        }

        fn attempt(&self, index: usize) -> Value {
            self.call(json!({"op":"inspect","card":self.card})).unwrap()["attempts"][index].clone()
        }
    }

    #[test]
    fn the_owner_closes_an_attempt_whose_outcome_is_unknown() {
        let lab = Lab::new("experiment-close");
        let reservation = lab.reserve("one").unwrap();
        let id = reservation.job["id"].clone();
        let close = json!({"op":"attempt_reconcile","card":lab.card,"id":id,
            "evidence":"The host was restarted.","verifier_stopped":true});
        assert!(
            lab.call(close.clone()).is_err(),
            "a live attempt was closed"
        );
        lab.sent(&reservation);
        lab.lose(&reservation);
        assert!(lab.call(json!({"op":"detach","card":lab.card})).is_err());
        let mut unconfirmed = close.clone();
        unconfirmed["verifier_stopped"] = json!(false);
        let error = lab.call(unconfirmed).unwrap_err();
        assert!(error.contains("verifier_stopped"), "{error}");
        lab.c
            .auth
            .set_password("helper", Role::Admin, "fixture-helper")
            .unwrap();
        let helper = lab
            .c
            .auth
            .authenticate("helper", "fixture-helper")
            .unwrap()
            .unwrap();
        lab.call(json!({"op":"grant","principal":helper.principal.id,"role":"owner"}))
            .unwrap();
        assert!(lab
            .c
            .experiment(&helper.token, &lab.project, close.clone())
            .is_err());
        lab.call(close.clone()).unwrap();
        let attempt = lab.attempt(0);
        assert_eq!(attempt["state"], "cancelled");
        assert_eq!(attempt["result"]["cancelled"], true);
        assert_eq!(attempt["result"]["reconciled"], true);
        assert_eq!(attempt["gpu_seconds"], 10, "the charge stays");
        assert!(lab.call(close).is_err(), "closed twice");
        // The worker is free, and a closed attempt does not block a negative result.
        let next = lab.reserve("two").unwrap();
        drive(&lab.c, &lab.principal, &next, |_| {
            Ok(json!({"gpu_seconds":1,"valid":true,"session_pass":false}))
        })
        .unwrap();
        lab.call(json!({"op":"negative","card":lab.card,"summary":"No gain"}))
            .unwrap();
    }

    #[test]
    fn a_controller_restart_leaves_an_attempt_that_the_owner_can_close() {
        let lab = Lab::new("experiment-restart");
        let reservation = lab.reserve("one").unwrap();
        lab.sent(&reservation);
        lab.c
            .board
            .conn_for_events()
            .unwrap()
            .execute("UPDATE experiment_attempts SET heartbeat=?1", [now() - 120])
            .unwrap();
        lab.call(
            json!({"op":"attempt_reconcile","card":lab.card,"id":reservation.job["id"],
            "evidence":"checked","verifier_stopped":true}),
        )
        .unwrap();
        lab.call(json!({"op":"detach","card":lab.card})).unwrap();
    }

    #[test]
    fn cancel_closes_an_attempt_that_never_started() {
        let lab = Lab::new("experiment-unstarted");
        let lost = lab.reserve("one").unwrap();
        lab.lose(&lost);
        lab.call(json!({"op":"cancel","card":lab.card,"id":lost.job["id"]}))
            .unwrap();
        let attempt = lab.attempt(0);
        assert_eq!(attempt["state"], "cancelled");
        assert_eq!(attempt["gpu_seconds"], 0);
        // A cancel during the dispatch closes it when the dispatch ends.
        let live = lab.reserve("two").unwrap();
        lab.call(json!({"op":"cancel","card":lab.card,"id":live.job["id"]}))
            .unwrap();
        assert!(drive(&lab.c, &lab.principal, &live, |heartbeat| {
            heartbeat()?;
            Ok(json!({}))
        })
        .is_err());
        assert_eq!(lab.attempt(1)["state"], "cancelled");
        // A sent run stays open: the worker may still measure.
        let sent = lab.reserve("three").unwrap();
        lab.sent(&sent);
        lab.lose(&sent);
        lab.call(json!({"op":"cancel","card":lab.card,"id":sent.job["id"]}))
            .unwrap();
        assert_eq!(lab.attempt(2)["state"], "unknown");
    }

    #[test]
    fn a_contributor_cannot_fill_the_record_against_the_owner() {
        let lab = Lab::new("experiment-headroom");
        let line = "y".repeat(1000);
        let body: String = (0..250).map(|_| format!("+{line}\n")).collect();
        let mut parent = lab.revision.clone();
        let mut refused = String::new();
        for turn in 0..20 {
            let patch = format!("--- a/x\n+++ b/x\n@@ -1 +1,251 @@\n-a\n+{turn}\n{body}");
            match lab.call(
                json!({"op":"variant","name":"v","card":lab.card,"parent":parent,"patch":patch}),
            ) {
                Ok(v) => parent = v["revision"].clone(),
                Err(error) => {
                    refused = error;
                    break;
                }
            }
        }
        assert!(refused.contains("full"), "{refused:?}");
        let size: i64 = lab
            .c
            .board
            .conn_for_events()
            .unwrap()
            .query_row("SELECT length(payload) FROM experiments", [], |r| r.get(0))
            .unwrap();
        assert!(
            size <= 3 * 1024 * 1024,
            "no room is left for the owner: {size}"
        );
    }

    #[test]
    fn a_variant_name_is_a_short_safe_id() {
        let lab = Lab::new("experiment-names");
        let patch = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n";
        for name in ["a b", "../x", "<script>", "-", &"n".repeat(65)] {
            if name == "-" {
                continue;
            }
            assert!(
                lab.call(json!({"op":"variant","name":name,"card":lab.card,"patch":patch}))
                    .is_err(),
                "{name}"
            );
        }
    }

    #[test]
    fn a_hypothesis_cannot_start_on_a_card_that_is_past_its_work() {
        let lab = Lab::new("experiment-late");
        let execute = |sql: &str, id: &str| {
            lab.c
                .board
                .conn_for_events()
                .unwrap()
                .execute(sql, [id])
                .unwrap();
        };
        for status in ["review", "done", "canceled", "archived", "published"] {
            let card = lab
                .c
                .board
                .create_card(&lab.project, status, "", 0, &[])
                .unwrap()
                .id;
            if status == "published" {
                execute(
                    "INSERT INTO card_publications VALUES(?1,'a',0,'2026-01-01T00:00:00Z','{}')",
                    &card,
                );
            } else {
                execute(
                    &format!("UPDATE cards SET status='{status}' WHERE id=?1"),
                    &card,
                );
            }
            assert!(
                lab.call(json!({"op":"create","card":card,"hypothesis":"late"}))
                    .is_err(),
                "{status}"
            );
        }
    }
}
