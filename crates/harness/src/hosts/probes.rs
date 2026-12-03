use super::*;
use crate::{
    controller::ScheduleRun,
    scheduler::{Schedule, ScheduleKind, ScheduleStore, ScheduleTarget},
};
use rusqlite::TransactionBehavior;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewProbe {
    name: String,
    probe: Probe,
    kind: ScheduleKind,
}

pub(crate) fn add_probe(c: &Controller, host_id: &str, input: NewProbe) -> Result<Value, String> {
    let host = c.hosts.host(host_id)?;
    if !label_ok(&input.name) || matches!(input.kind, ScheduleKind::Interval { seconds: 0 }) {
        return Err("Give the probe a name and a positive interval.".into());
    }
    input.probe.validate()?;
    let id = format!("probe-{}", Uuid::new_v4());
    let mut db = c.schedules.lock()?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(error)?;
    // This stores General as the schedule owner. The probe runs in the
    // controller, not as an agent with access to a profile's state.
    let schedule = ScheduleStore::insert_target(
        &tx,
        &ScheduleTarget::HostProbe { id: id.clone() },
        "",
        &host.project_id,
        input.kind,
        Utc::now(),
    )?;
    let entry = ProbeEntry {
        id,
        host_id: host.id,
        name: input.name,
        probe: input.probe,
        schedule_id: schedule.id,
        last: None,
    };
    c.hosts.save_probe(&entry)?;
    tx.commit().map_err(error)?;
    Ok(json!(entry))
}

pub(crate) fn run_probe(c: &Controller, host: &str, id: &str) -> Result<Value, String> {
    let entry = c.hosts.probe(id)?;
    if entry.host_id != host {
        return Err("Probe not found on this host.".into());
    }
    let schedule = c
        .schedules
        .get(&entry.schedule_id)?
        .ok_or("Probe has no schedule.")?;
    Ok(json!(fire_probe(c, &schedule, false)?))
}

pub(crate) fn fire_probe(
    c: &Controller,
    schedule: &Schedule,
    due_only: bool,
) -> Result<ScheduleRun, String> {
    let ScheduleTarget::HostProbe { id } = &schedule.target else {
        return Err("Not a health probe schedule.".into());
    };
    let entry = c.hosts.probe(id)?;
    let host = c.hosts.host(&entry.host_id)?;
    if schedule.project_id != host.project_id
        || schedule.id != entry.schedule_id
        || schedule.profile_id != crate::profiles::GENERAL
    {
        return Err("Probe schedule does not match the host.".into());
    }
    let now = Utc::now();
    let target = format!("{}: {}", host.name, entry.name);
    let report = |ok, detail| ScheduleRun {
        schedule_id: schedule.id.clone(),
        target: target.clone(),
        ok,
        detail,
        at: now,
    };
    // Keep due probes independent of in-flight SSH changes. Do not advance a
    // deferred schedule; the controller can try again on the next sweep.
    let _lock = match c.hosts.lock_host(&host.id) {
        Ok(lock) => lock,
        Err(err) => return Ok(report(false, err)),
    };
    let mut entry = c.hosts.probe(id)?;
    let prior = entry.last.as_ref().map(|p| p.ok);
    {
        let mut db = c.schedules.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        let current =
            ScheduleStore::get_in(&tx, &schedule.id)?.ok_or("Probe schedule not found.")?;
        if due_only && (!current.enabled || current.next_at > now) {
            return Ok(report(false, "The probe is not due.".into()));
        }
        ScheduleStore::mark_run_in(&tx, &schedule.id, now)?;
        tx.commit().map_err(error)?;
    }
    let settings = c.board.project_settings(&host.project_id).map_err(error)?;
    let (result, evidence, _) = if settings.network_forbidden() {
        (
            Err("The project does not allow network execution.".into()),
            Vec::new(),
            false,
        )
    } else {
        runs::remote(
            c,
            &host,
            &|| Ok(()),
            |cmd| !cmd.mutates() && entry.probe.command() == Some(cmd),
            |ssh| entry.probe.check(ssh, &host, false),
        )
    };
    let ok = result.is_ok();
    let mut detail = result.unwrap_or_else(|err| err);
    if let Some(out) = evidence.last().filter(|out| !out.output.is_empty()) {
        detail.push('\n');
        detail.push_str(&out.output);
    }
    entry.last = Some(ProbeResult {
        at: now,
        ok,
        detail: detail.clone(),
    });
    c.hosts.save_probe(&entry)?;
    if !ok && prior != Some(false) {
        c.notifications.append(
            crate::notifications::NotificationKind::Warning,
            "Host health probe failed",
            &format!(
                "{target}: {}",
                detail.lines().next().unwrap_or("Probe failed.")
            ),
            None,
            None,
        )?;
    }
    Ok(report(ok, detail))
}

impl Store {
    fn probe(&self, id: &str) -> Result<ProbeEntry, String> {
        let text: String = self
            .db()?
            .query_row("SELECT data FROM host_probes WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .optional()
            .map_err(error)?
            .ok_or("Probe not found.")?;
        parse(&text)
    }

    pub(super) fn probes(&self, host: &str) -> Result<Vec<ProbeEntry>, String> {
        self.db()?
            .prepare("SELECT data FROM host_probes WHERE host_id=?1 ORDER BY id")
            .map_err(error)?
            .query_map([host], |r| r.get::<_, String>(0))
            .map_err(error)?
            .map(|r| parse(&r.map_err(error)?))
            .collect()
    }

    fn save_probe(&self, probe: &ProbeEntry) -> Result<(), String> {
        self.db()?
            .execute(
                "INSERT INTO host_probes(id,host_id,data) VALUES(?1,?2,?3)
             ON CONFLICT(id) DO UPDATE SET data=excluded.data",
                params![probe.id, probe.host_id, encode(probe)?],
            )
            .map_err(error)?;
        Ok(())
    }
}
