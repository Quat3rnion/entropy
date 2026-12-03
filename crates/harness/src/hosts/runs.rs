use super::{
    tasks::{Remote, Stage},
    *,
};
use crate::{board::CardStatus, effect::effect_key, lifecycle::TerminalKind, recipes::Snapshot};

const UNKNOWN: &str = "The SSH effect may have run. Inspect the host before any further change. Entropy will not replay it.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Start {
    project_id: String,
    host_id: String,
    recipe: String,
}

pub(crate) fn start_recipe(c: &Controller, input: Start) -> Result<Value, String> {
    let Start {
        project_id,
        host_id,
        recipe,
    } = input;
    let host = c.hosts.host(&host_id)?;
    if host.project_id != project_id || !host.runbooks.contains(&recipe) {
        return Err("The host does not allow this runbook in this project.".into());
    }
    let settings = c.board.project_settings(&project_id).map_err(error)?;
    if settings.network_forbidden() {
        return Err("The project does not allow network execution.".into());
    }
    if host.pin.is_none() {
        return Err("An operator must confirm the SSH host key before a dry run.".into());
    }
    let _lock = c.hosts.lock_host(&host_id)?;
    let snapshot = crate::recipes::runbook_pin(c, &project_id, &recipe, Some(&host_id))?;
    let book = snapshot.runbook().ok_or("Invalid runbook snapshot.")?;
    let card = crate::recipes::enqueue(c, &project_id, &snapshot, None)?;
    let mut run = Run {
        card_id: card.id,
        host_id,
        name: recipe,
        created_at: Utc::now(),
        state: State::Planning,
        dry_run: None,
        approval: None,
        steps: BTreeMap::new(),
        reason: None,
        worker_id: None,
        rollback_challenge: None,
        effect: None,
    };
    begin_worker(c, &mut run, State::Planning)?;
    let beat = heartbeat(c, &run)?;
    let (result, evidence, _) = observe(c, &host, book, &beat);
    match result.and_then(|plan| {
        let fingerprint = target_hash(&host, &plan)?;
        let now = Utc::now();
        let hash = effect_key(&[
            "host-dry-run-v1",
            &run.card_id,
            &snapshot.pin.hash,
            &fingerprint,
            &now.to_rfc3339(),
        ]);
        let expires_at = now + chrono::TimeDelta::minutes(host.max_dry_run_minutes.into());
        Ok(DryRun {
            plan,
            hash,
            fingerprint,
            expires_at,
        })
    }) {
        Ok(plan) => {
            record(&mut run, "dry_run", evidence, None);
            run.dry_run = Some(plan);
            finish_worker(c, &mut run, State::AwaitingApproval, None)?;
        }
        Err(err) => {
            record(&mut run, "dry_run", evidence, Some(err.clone()));
            finish_worker(c, &mut run, State::Failed, Some(err))?;
        }
    }
    Ok(worker_view(&run))
}

fn target_hash(host: &Host, plan: &Plan) -> Result<String, String> {
    let pin = host.pin.as_ref().ok_or("This host has no trusted key.")?;
    Ok(effect_key(&[
        "host-target-v1",
        &host.id,
        &pin.fingerprint,
        &encode(plan)?,
    ]))
}

pub(crate) fn approve(c: &Controller, card: &str, input: Approval) -> Result<Value, String> {
    let mut run = c.hosts.run(card)?;
    let _lock = c.hosts.lock_host(&run.host_id)?;
    run = c.hosts.run(card)?;
    if run.state != State::AwaitingApproval {
        return Err("This run is not waiting for approval.".into());
    }
    let dry = run.dry_run.as_ref().ok_or("No dry run to approve.")?;
    if dry.hash != input.hash || dry.fingerprint != input.fingerprint {
        return Err("Approval must match the exact dry-run hash and target fingerprint.".into());
    }
    if !fresh(dry) {
        mark_stale(c, &mut run)?;
    } else {
        run.approval = Some(input);
        run.state = State::Approved;
        c.hosts.save_run(&run)?;
    }
    Ok(worker_view(&run))
}

fn fresh(dry: &DryRun) -> bool {
    Utc::now() < dry.expires_at
}

fn mark_stale(c: &Controller, run: &mut Run) -> Result<(), String> {
    finish_worker(
        c,
        run,
        State::Stale,
        Some("The dry run is stale. Start a new dry run before applying.".into()),
    )
}

fn resolve(c: &Controller, run: &Run) -> Result<(Host, Snapshot), String> {
    let host = c.hosts.host(&run.host_id)?;
    let card = c.board.card(&run.card_id).map_err(error)?;
    if card.project_id != host.project_id || !host.runbooks.contains(&run.name) {
        return Err("This host does not allow the pinned runbook.".into());
    }
    if c.board
        .project_settings(&card.project_id)
        .map_err(error)?
        .network_forbidden()
    {
        return Err("The project does not allow network execution.".into());
    }
    let snapshot = c.board.recipe_snapshot(&run.card_id).map_err(error)?;
    Ok((host, snapshot))
}

pub(crate) fn apply(c: &Controller, card: &str) -> Result<Value, String> {
    let mut run = c.hosts.run(card)?;
    let _lock = c.hosts.lock_host(&run.host_id)?;
    run = c.hosts.run(card)?;
    if run.state != State::Approved {
        return Err("An operator must approve a fresh dry run before applying it.".into());
    }
    let dry = run.dry_run.clone().ok_or("No dry run to apply.")?;
    if !run.approval.as_ref().is_some_and(|approval| {
        approval.hash == dry.hash && approval.fingerprint == dry.fingerprint
    }) {
        return Err("The operator approval does not match the recorded dry run.".into());
    }
    if !fresh(&dry) {
        mark_stale(c, &mut run)?;
        return Ok(worker_view(&run));
    }
    c.hosts.ensure_no_unknown(&run.host_id)?;
    let (host, snapshot) = resolve(c, &run)?;
    let book = snapshot.runbook().ok_or("Invalid runbook snapshot.")?;
    // Recheck before any mutation. A failure to read state is not an apply
    // failure: it means the plan cannot be used.
    let (current, evidence, _) = observe(c, &host, book, &|| Ok(()));
    let current = current.and_then(|plan| target_hash(&host, &plan));
    if current.as_ref().ok() != Some(&dry.fingerprint) || !fresh(&dry) {
        record(
            &mut run,
            "recheck",
            evidence,
            Some(current.err().unwrap_or_else(|| {
                "The approved target fingerprint or dry-run deadline no longer matches.".into()
            })),
        );
        mark_stale(c, &mut run)?;
        return Ok(worker_view(&run));
    }
    begin_worker(c, &mut run, State::Applying)?;
    if dry.plan.changes() {
        begin_effect(c, &mut run, "apply", &dry.hash)?;
    }
    let beat = heartbeat(c, &run)?;
    let (applied, evidence, uncertain) = remote(
        c,
        &host,
        &beat,
        |cmd| book.permits(Stage::Apply, cmd),
        |ssh| book.apply(ssh, &dry.plan),
    );
    record(&mut run, "apply", evidence, applied.as_ref().err().cloned());
    if uncertain {
        interrupted(c, &mut run, "apply")?;
        return Ok(worker_view(&run));
    }
    if let Some(key) = &run.effect {
        c.effects
            .complete(key, if applied.is_ok() { "applied" } else { "failed" })?;
    }
    if let Err(err) = applied {
        finish_worker(c, &mut run, State::Failed, Some(err))?;
        return Ok(worker_view(&run));
    }
    // Save the apply evidence before starting health checks.
    c.hosts.save_run(&run)?;
    beat()?;
    let (health, evidence, _) = remote(
        c,
        &host,
        &beat,
        |cmd| book.permits(Stage::Health, cmd),
        |ssh| book.health(ssh, &host),
    );
    record(&mut run, "health", evidence, health.as_ref().err().cloned());
    let state = match (health.is_ok(), dry.plan.changes()) {
        (true, _) => State::Passed,
        (false, true) => State::RollbackOffered,
        (false, false) => State::Failed,
    };
    finish_worker(c, &mut run, state, health.err())?;
    if state != State::Passed {
        let _ = c.notifications.append(
            crate::notifications::NotificationKind::Failed,
            "Host runbook health failed",
            &format!("{}: {}", host.name, run.name),
            Some(card),
            None,
        );
    }
    Ok(worker_view(&run))
}

pub(crate) fn prepare_rollback(c: &Controller, card: &str) -> Result<Value, String> {
    let mut run = c.hosts.run(card)?;
    let _lock = c.hosts.lock_host(&run.host_id)?;
    run = c.hosts.run(card)?;
    check_rollback(c, &run)?;
    let challenge = Uuid::new_v4().to_string();
    run.rollback_challenge = Some(challenge.clone());
    run.state = State::RollbackArmed;
    c.hosts.save_run(&run)?;
    Ok(json!({"run":worker_view(&run),"challenge":challenge}))
}

fn check_rollback(c: &Controller, run: &Run) -> Result<(), String> {
    if !matches!(run.state, State::RollbackOffered | State::RollbackArmed) {
        return Err("This run does not offer a rollback.".into());
    }
    c.hosts.ensure_no_unknown(&run.host_id)?;
    if run.effect.is_none() || c.hosts.last_effect(&run.host_id)? != run.effect {
        return Err("The host had a newer change. The recorded rollback cannot run.".into());
    }
    Ok(())
}

pub(crate) fn rollback(c: &Controller, card: &str, challenge: &str) -> Result<Value, String> {
    let mut run = c.hosts.run(card)?;
    let _lock = c.hosts.lock_host(&run.host_id)?;
    run = c.hosts.run(card)?;
    check_rollback(c, &run)?;
    if run.state != State::RollbackArmed || run.rollback_challenge.as_deref() != Some(challenge) {
        return Err("Prepare rollback and confirm the current challenge first.".into());
    }
    let dry = run
        .dry_run
        .clone()
        .ok_or("Missing recorded rollback plan.")?;
    let (host, snapshot) = resolve(c, &run)?;
    let book = snapshot.runbook().ok_or("Invalid runbook snapshot.")?;
    // Verify the authenticated channel before consuming the challenge.
    let (current, _, _) = observe(c, &host, book, &|| Ok(()));
    book.validate_rollback_target(&dry.plan, &current?)?;
    run.rollback_challenge = None;
    begin_worker(c, &mut run, State::RollingBack)?;
    begin_effect(c, &mut run, "rollback", &dry.hash)?;
    let beat = heartbeat(c, &run)?;
    let (result, evidence, uncertain) = remote(
        c,
        &host,
        &beat,
        |cmd| book.permits(Stage::Rollback, cmd),
        |ssh| book.rollback(ssh, &dry.plan),
    );
    record(
        &mut run,
        "rollback",
        evidence,
        result.as_ref().err().cloned(),
    );
    if uncertain {
        interrupted(c, &mut run, "rollback")?;
    } else {
        c.effects.complete(
            run.effect.as_deref().ok_or("Missing rollback intent.")?,
            if result.is_ok() {
                "rolled_back"
            } else {
                "failed"
            },
        )?;
        let state = if result.is_ok() {
            State::RolledBack
        } else {
            State::RollbackFailed
        };
        finish_worker(c, &mut run, state, result.err())?;
    }
    Ok(worker_view(&run))
}

fn observe(
    c: &Controller,
    host: &Host,
    book: &Runbook,
    beat: &dyn Fn() -> Result<(), String>,
) -> (Result<Plan, String>, Vec<StepOutput>, bool) {
    remote(
        c,
        host,
        beat,
        |cmd| book.permits(Stage::DryRun, cmd) && !cmd.mutates(),
        |ssh| book.inspect(ssh),
    )
}

pub(super) fn remote<T>(
    c: &Controller,
    host: &Host,
    beat: &dyn Fn() -> Result<(), String>,
    allowed: impl Fn(tasks::Command) -> bool,
    action: impl FnOnce(&mut Remote<'_>) -> Result<T, String>,
) -> (Result<T, String>, Vec<StepOutput>, bool) {
    let execute = |command: tasks::Command, argv: &[String]| {
        if !allowed(command) {
            return Err("The host command allowlist refused this operation.".into());
        }
        c.hosts.ssh(host, argv, command.mutates(), beat)
    };
    let mut remote = Remote {
        execute: &execute,
        evidence: Vec::new(),
        uncertain: false,
    };
    let result = action(&mut remote);
    (result, remote.evidence, remote.uncertain)
}

fn record(run: &mut Run, phase: &str, output: Vec<StepOutput>, error: Option<String>) {
    let state = if error.is_none() { "passed" } else { "failed" };
    run.steps.insert(
        phase.into(),
        Evidence {
            state: state.into(),
            output,
            error,
        },
    );
}

fn begin_worker(c: &Controller, run: &mut Run, state: State) -> Result<(), String> {
    let expected = match state {
        State::Planning => CardStatus::Draft,
        State::Applying => CardStatus::PlanReady,
        State::RollingBack => CardStatus::Blocked,
        _ => return Err("Invalid host worker stage.".into()),
    };
    if c.board.card(&run.card_id).map_err(error)?.status != expected {
        return Err("The board card no longer allows this runbook stage.".into());
    }
    run.state = state;
    run.worker_id = None;
    c.hosts.save_run(run)?;
    let worker = c
        .lifecycle
        .start(&run.card_id, &Uuid::new_v4().to_string(), "host-runbook")
        .map_err(error)?;
    run.worker_id = Some(worker.id);
    c.hosts.save_run(run)?;
    c.board
        .runbook_phase(&run.card_id, CardStatus::Running, state.key())
        .map_err(error)
}

fn heartbeat<'a>(
    c: &'a Controller,
    run: &Run,
) -> Result<impl Fn() -> Result<(), String> + 'a, String> {
    let id = run.worker_id.clone().ok_or("No runbook worker.")?;
    let state = run.state.key();
    Ok(move || c.lifecycle.heartbeat(&id, state, None).map_err(error))
}

fn begin_effect(c: &Controller, run: &mut Run, phase: &str, hash: &str) -> Result<(), String> {
    let key = effect_key(&["host-effect-v1", &run.card_id, phase, hash]);
    if c.effects.get(&key)?.is_some() {
        return Err("This SSH effect already has an intent and cannot be replayed.".into());
    }
    c.effects.begin(&key, &run.card_id)?;
    run.effect = Some(key.clone());
    c.hosts
        .db()?
        .execute(
            "INSERT INTO host_mutations(host_id,effect) VALUES(?1,?2)",
            params![run.host_id, key],
        )
        .map_err(error)?;
    c.hosts.save_run(run)
}

fn interrupted(c: &Controller, run: &mut Run, phase: &str) -> Result<(), String> {
    let evidence = run.steps.entry(phase.into()).or_insert_with(|| Evidence {
        state: "unknown".into(),
        output: Vec::new(),
        error: None,
    });
    evidence.state = "unknown".into();
    evidence.error = Some(UNKNOWN.into());
    finish_worker(c, run, State::Unknown, Some(UNKNOWN.into()))
}

fn finish_worker(
    c: &Controller,
    run: &mut Run,
    state: State,
    reason: Option<String>,
) -> Result<(), String> {
    run.state = state;
    run.reason = reason;
    c.hosts.save_run(run)?;
    sync_card(c, run)
}

fn sync_card(c: &Controller, run: &Run) -> Result<(), String> {
    let (status, terminal) = match run.state {
        State::AwaitingApproval | State::Approved => (CardStatus::PlanReady, TerminalKind::Review),
        State::Passed => (CardStatus::Review, TerminalKind::Review),
        _ => (CardStatus::Blocked, TerminalKind::Blocked),
    };
    if let Some(worker) = c
        .lifecycle
        .run_for_card(&run.card_id)
        .map_err(error)?
        .filter(|r| r.terminal.is_none())
    {
        c.lifecycle.terminal(&worker.id, terminal).map_err(error)?;
    }
    if c.board.card(&run.card_id).is_ok_and(|card| {
        matches!(
            card.status,
            CardStatus::Done | CardStatus::Canceled | CardStatus::Archived
        )
    }) {
        return Ok(());
    }
    c.board
        .runbook_phase(
            &run.card_id,
            status,
            run.reason.as_deref().unwrap_or_else(|| run.state.key()),
        )
        .map_err(error)
}

pub(crate) fn recover(c: &Controller) -> Result<(), String> {
    let rows: Vec<Run> = {
        let db = c.hosts.db()?;
        let mut stmt = db.prepare("SELECT data FROM host_runs").map_err(error)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(error)?;
        rows.map(|row| parse(&row.map_err(error)?))
            .collect::<Result<_, _>>()?
    };
    for mut run in rows {
        let Ok(_lock) = c.hosts.lock_host(&run.host_id) else {
            continue;
        };
        run = c.hosts.run(&run.card_id)?;
        match run.state {
            State::Planning => finish_worker(
                c,
                &mut run,
                State::Failed,
                Some("The controller stopped during the dry run. Start a new dry run.".into()),
            )?,
            State::Applying => interrupted(c, &mut run, "apply")?,
            State::RollingBack => interrupted(c, &mut run, "rollback")?,
            _ => {
                if c.board
                    .card(&run.card_id)
                    .is_ok_and(|card| card.status == CardStatus::Running)
                {
                    sync_card(c, &run)?;
                }
            }
        }
    }
    Ok(())
}

impl Store {
    fn save_run(&self, run: &Run) -> Result<(), String> {
        self.db()?
            .execute(
                "INSERT INTO host_runs(card_id,host_id,state,data) VALUES (?1,?2,?3,?4)
             ON CONFLICT(card_id) DO UPDATE SET state=excluded.state,data=excluded.data",
                params![run.card_id, run.host_id, run.state.key(), encode(run)?],
            )
            .map_err(error)?;
        Ok(())
    }

    fn run(&self, card: &str) -> Result<Run, String> {
        let data: String = self
            .db()?
            .query_row("SELECT data FROM host_runs WHERE card_id=?1", [card], |r| {
                r.get(0)
            })
            .optional()
            .map_err(error)?
            .ok_or("Host run not found.")?;
        parse(&data)
    }

    fn ensure_no_unknown(&self, host: &str) -> Result<(), String> {
        if self
            .db()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM host_runs AS r JOIN hosts AS h ON h.id=r.host_id
             WHERE (h.id=?1 OR json_extract(h.data,'$.pin.fingerprint')=
                 (SELECT json_extract(data,'$.pin.fingerprint') FROM hosts WHERE id=?1))
             AND r.state IN ('unknown','applying','rolling_back'))",
                [host],
                |row| row.get::<_, bool>(0),
            )
            .map_err(error)?
        {
            return Err(UNKNOWN.into());
        }
        Ok(())
    }

    fn last_effect(&self, host: &str) -> Result<Option<String>, String> {
        self.db()?
            .query_row(
                "SELECT m.effect FROM host_mutations AS m JOIN hosts AS h ON h.id=m.host_id
             WHERE h.id=?1 OR json_extract(h.data,'$.pin.fingerprint')=
                 (SELECT json_extract(data,'$.pin.fingerprint') FROM hosts WHERE id=?1)
             ORDER BY m.seq DESC LIMIT 1",
                [host],
                |r| r.get(0),
            )
            .optional()
            .map_err(error)
    }
}

pub(crate) fn get(c: &Controller, card: &str) -> Result<Value, String> {
    Ok(worker_view(&c.hosts.run(card)?))
}

pub(super) fn summary(run: &Run) -> Value {
    json!({"card_id":run.card_id,"host_id":run.host_id,"name":run.name,"state":run.state,
        "created_at":run.created_at,"dry_run":run.dry_run,"reason":run.reason})
}

fn worker_view(run: &Run) -> Value {
    let mut summary = summary(run);
    summary["progress"] = json!(tasks::recipe_rows(run));
    summary
}

pub(crate) fn progress(c: &Controller, card: &str) -> Result<Value, String> {
    let run = c.hosts.run(card)?;
    Ok(
        json!({"pin":c.board.recipe_snapshot(card).map_err(error)?.pin, "progress":tasks::recipe_rows(&run),
        "runbook":summary(&run)}),
    )
}

pub(crate) fn agent(c: &Controller, args: &Value, project: &str) -> Result<Value, String> {
    #[derive(Deserialize)]
    #[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
    enum Request {
        List,
        Read { card_id: String },
        DryRun { host_id: String, recipe: String },
    }
    let request: Request = serde_json::from_value(args.clone()).map_err(|_| "Use list, read with a card ID, or dry_run with a host and recipe. No command arguments are accepted.")?;
    match request {
        Request::List => {
            let rows: Vec<_> = c
                .hosts
                .list_hosts(Some(project))?
                .into_iter()
                .filter(|host| host.pin.is_some())
                .map(|host| json!({"id":host.id,"name":host.name,"runbooks":host.runbooks}))
                .collect();
            Ok(json!(rows))
        }
        Request::Read { card_id } => {
            let card = c.board.card(&card_id).map_err(error)?;
            if card.project_id != project {
                return Err("No host run on this project card.".into());
            }
            Ok(summary(&c.hosts.run(&card_id)?))
        }
        Request::DryRun { host_id, recipe } => {
            let result = start_recipe(
                c,
                Start {
                    project_id: project.into(),
                    host_id,
                    recipe,
                },
            )?;
            // Evidence remains on the card; raw host output is not model input.
            let mut result = result;
            result.as_object_mut().unwrap().remove("progress");
            Ok(result)
        }
    }
}
