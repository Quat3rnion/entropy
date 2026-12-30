use super::*;

impl Controller {
    /// Reconcile intents left by a crash before any new dispatch. The observer
    /// supplies what actually happened on disk for each intent.
    pub fn reconcile_before_dispatch<F>(&self, observer: F) -> Result<Vec<RecoveryAction>, String>
    where
        F: Fn(&Intent) -> (Revision, bool),
    {
        let mut actions = Vec::new();
        for intent in self.journal.unresolved().map_err(|e| e.to_string())? {
            if intent.tool.starts_with("publish.") {
                // Only the publisher can observe its downstream effects.
                continue;
            }
            let (revision, log_exists) = observer(&intent);
            actions.push(
                self.journal
                    .reconcile(&intent, &revision, log_exists)
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(actions)
    }

    /// Execute one schedule now: ready and start a card, or send a raw
    /// prompt through orchestrator chat. The run is recorded even on failure.
    pub fn run_schedule(&self, id: &str) -> Result<ScheduleRun, String> {
        self.run_schedule_in(id, None)
    }

    /// An inline drain cannot take the next item until this one returns.
    pub(crate) fn run_schedule_in(
        &self,
        id: &str,
        inline_queue_provider: Option<&str>,
    ) -> Result<ScheduleRun, String> {
        self.run_schedule_with(id, inline_queue_provider, false)
    }

    /// `only_if_due` is for the sweep, which works from an older snapshot:
    /// the schedule is read again under the firing claim.
    fn run_schedule_with(
        &self,
        id: &str,
        inline_queue_provider: Option<&str>,
        only_if_due: bool,
    ) -> Result<ScheduleRun, String> {
        let schedule = self
            .schedules
            .get(id)?
            .ok_or_else(|| format!("no schedule {id}"))?;
        let now = chrono::Utc::now();
        // Held until next_at moves, after the run is recorded.
        let mut firing = None;
        if matches!(
            schedule.target,
            ScheduleTarget::Card { .. } | ScheduleTarget::Prompt { .. }
        ) {
            // One firing at a time: the claim is held until this run is
            // recorded, including any wait to retry that holds no slot.
            let skip = |detail: &str| ScheduleRun {
                schedule_id: id.to_string(),
                target: format!("schedule:{id}"),
                ok: false,
                detail: detail.into(),
                at: now,
            };
            let Some(claim) = FiringClaim::take(&self.schedule_firings, id) else {
                return Ok(skip("deferred: this schedule is already running"));
            };
            if only_if_due
                && !self
                    .schedules
                    .get(id)?
                    .is_some_and(|current| current.enabled && current.next_at <= now)
            {
                return Ok(skip("skipped: this schedule is no longer due"));
            }
            firing = Some(claim);
        }
        let (target, ok, detail) = match &schedule.target {
            ScheduleTarget::Goal { id } => return crate::goals::run(self, &schedule, id, false),
            ScheduleTarget::Recipe { .. } => return crate::recipes::fire(self, &schedule, false),
            ScheduleTarget::HostProbe { .. } => {
                return crate::hosts::fire_probe(self, &schedule, false)
            }
            ScheduleTarget::Card { id: card_id } => {
                use crate::card_run_lifecycle::AdmissionRefusal;
                let dispatch = (|| -> Result<(), AdmissionRefusal> {
                    let card = self
                        .board
                        .card(card_id)
                        .map_err(|error| error.to_string())?;
                    if card.project_id != schedule.project_id
                        || card.owner_profile != schedule.profile_id
                    {
                        return Err(AdmissionRefusal::permanent(
                            "The scheduled card is not owned by this profile.",
                        ));
                    }
                    if card.recipe.is_some() {
                        return Err(AdmissionRefusal::permanent(
                            "Use a recipe schedule to start a new run.",
                        ));
                    }
                    self.active_profile(&schedule.project_id, &schedule.profile_id)?;
                    crate::spending::refresh_pauses(self, &card.project_id)?;
                    self.board.ready_scheduled_card(card_id)?;
                    self.dispatch_card(&card.project_id, card_id, Some(&schedule.profile_id))
                })();
                if let Err(refusal) = &dispatch {
                    if refusal.temporary {
                        // A disabled schedule never comes due and a manual run
                        // queues nothing, so nothing retries it. Say so.
                        let prefix = if schedule.enabled {
                            "deferred: "
                        } else {
                            "not retried: the schedule is disabled; "
                        };
                        return Ok(ScheduleRun {
                            schedule_id: id.to_owned(),
                            target: format!("card:{card_id}"),
                            ok: false,
                            detail: format!("{prefix}{}", TraceStore::redact(&refusal.reason)),
                            at: now,
                        });
                    }
                }
                let (ok, detail) = match dispatch {
                    Ok(()) => (true, format!("card {card_id} dispatched")),
                    Err(refusal) => (
                        false,
                        format!("card {card_id} was not dispatched: {}", refusal.reason),
                    ),
                };
                let detail = if ok {
                    detail
                } else {
                    let detail = TraceStore::redact(&detail);
                    match self.board.record_schedule_failure(card_id, &detail) {
                        Ok(()) | Err(crate::board::BoardError::NotFound(_)) => {}
                        Err(error) => return Err(error.to_string()),
                    }
                    detail
                };
                (format!("card:{card_id}"), ok, detail)
            }
            ScheduleTarget::Prompt { text } => {
                let profile = self.active_profile(&schedule.project_id, &schedule.profile_id)?;
                // Fail fast at the concurrency gate: a busy provider defers
                // the run (no mark_run) so the next sweep retries it. Chat
                // itself would fail fast too, but we distinguish "deferred"
                // from "failed" so the notification reads honestly.
                let label = format!("prompt:{}", text.chars().take(48).collect::<String>());
                if inline_queue_provider.is_none()
                    && self.queue.has_target("schedule", id).unwrap_or(false)
                {
                    return Ok(ScheduleRun {
                        schedule_id: id.to_string(),
                        target: label,
                        ok: false,
                        detail: "deferred: this schedule is already queued".into(),
                        at: now,
                    });
                }
                let provider = self
                    .profile_targets(&profile, None, None)
                    .map(|(provider, _)| provider);
                // Probe the gate and release the probe at once: chat takes its
                // own permit. Holding this one across chat() made a cap of 1
                // refuse every scheduled prompt.
                match provider
                    .filter(|provider| inline_queue_provider.is_none_or(|id| id == provider.id))
                {
                    Some(provider) => match self.gate.try_acquire(&provider.id) {
                        Ok(probe) => drop(probe),
                        Err(busy) => {
                            // Queue for retry in FIFO order rather than
                            // relying on sweep timing.
                            let queued = self
                                .queue
                                .enqueue(&provider.id, "schedule", id, &schedule.project_id)
                                .map_err(|err| err.to_string())?;
                            return Ok(ScheduleRun {
                                schedule_id: id.to_string(),
                                target: label,
                                ok: false,
                                detail: format!("deferred: {busy}; queued as {}", queued.id),
                                at: now,
                            });
                        }
                    },
                    None => {}
                }
                let inline_deferral = std::cell::Cell::new(None);
                let response = self.chat_with_kind(
                    &schedule.project_id,
                    None,
                    text,
                    ChatSelection {
                        inline_queue_provider,
                        inline_deferral: inline_queue_provider.map(|_| &inline_deferral),
                        ..Default::default()
                    },
                    &[],
                    None,
                    UsageKind::Schedule,
                    Some(&profile.id),
                    None,
                );
                if let Some(provider) = inline_deferral.into_inner() {
                    let queued =
                        self.queue
                            .enqueue(&provider, "schedule", id, &schedule.project_id)?;
                    return Ok(ScheduleRun {
                        schedule_id: id.into(),
                        target: label,
                        ok: false,
                        detail: format!("deferred: the new provider has waiting work or no free slot; queued as {}", queued.id),
                        at: now,
                    });
                }
                let (ok, detail) = match response {
                    Ok(response) => match response.error {
                        Some(error) => (false, error),
                        None => (true, response.text),
                    },
                    Err(error) => (false, error),
                };
                (label, ok, detail)
            }
        };
        self.schedules.mark_run(id, now)?;
        drop(firing);
        let _ = self.notifications.append(
            crate::notifications::NotificationKind::Dispatched,
            if ok {
                "Schedule ran"
            } else {
                "Schedule failed"
            },
            &format!("{target}: {detail}"),
            None,
            Some(id),
        );
        Ok(ScheduleRun {
            schedule_id: id.to_string(),
            target,
            ok,
            detail,
            at: now,
        })
    }

    /// The server's schedule sweep. A scheduled prompt can run for a long
    /// time, so it runs on its own thread: a long prompt must not stall the
    /// forge waits, the card sweep and the pruning that follow on the sweep
    /// thread. The firing claim keeps a schedule from firing twice.
    pub fn sweep_due_schedules(self: &Arc<Self>) -> Result<Vec<ScheduleRun>, String> {
        self.run_due_schedules_in(Some(self))
    }

    /// Recover dead docs workers, then run queued documentation jobs. The
    /// server maintenance sweep calls this; tests call it directly.
    pub fn sweep_docs_jobs(&self) -> Result<u32, String> {
        if let Err(err) = self.docs.recover_stale_jobs() {
            eprintln!("docs job recovery failed: {err}");
        }
        // Documentation libraries are shared, so a job may fetch any
        // library's source. The egress allowlist is the union of the
        // projects' browser allowlists, the same source web_fetch reads;
        // a host no project allows stays denied as non-public.
        let mut allowlist: Vec<String> = Vec::new();
        for project in self.board.projects().map_err(|err| err.to_string())? {
            let settings = self
                .board
                .project_settings(&project.id)
                .map_err(|err| err.to_string())?;
            for entry in settings.sandbox.browser_allowlist {
                if !allowlist
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&entry))
                {
                    allowlist.push(entry);
                }
            }
        }
        let config = crate::docs_cache::FetchConfig {
            allowlist,
            controller_address: self.browser.controller_address(),
            politeness_ms: None,
        };
        let context = crate::docs_cache::JobContext {
            store: &self.docs,
            effects: &self.effects,
            resources: self.resources.clone(),
            config,
            usage: Some(self.usage.as_ref()),
            secrets: Some(self.secrets.as_ref()),
        };
        context.run_pending()
    }

    /// Run every enabled schedule whose next time has passed.
    pub fn run_due_schedules(&self) -> Result<Vec<ScheduleRun>, String> {
        self.run_due_schedules_in(None)
    }

    fn run_due_schedules_in(&self, detach: Option<&Arc<Self>>) -> Result<Vec<ScheduleRun>, String> {
        let due = self.schedules.due(chrono::Utc::now())?;
        let mut runs = Vec::new();
        for schedule in due {
            // An archived specialist does not run. Keep its schedules visible
            // for review without holding up unrelated due work.
            if !matches!(schedule.target, ScheduleTarget::Card { .. })
                && self
                    .profiles
                    .get(&schedule.project_id, &schedule.profile_id)?
                    .archived
            {
                self.schedules.set_enabled(&schedule.id, false)?;
                continue;
            }
            match &schedule.target {
                ScheduleTarget::Goal { id } => {
                    runs.push(crate::goals::run(self, &schedule, id, true)?)
                }
                ScheduleTarget::Recipe { .. } => {
                    runs.push(crate::recipes::fire(self, &schedule, true)?)
                }
                ScheduleTarget::HostProbe { .. } => {
                    runs.push(crate::hosts::fire_probe(self, &schedule, true)?)
                }
                ScheduleTarget::Prompt { .. } if detach.is_some() => {
                    let controller = Arc::clone(detach.expect("checked"));
                    let id = schedule.id.clone();
                    std::thread::Builder::new()
                        .name("scheduled-prompt".into())
                        .spawn(move || {
                            if let Err(error) = controller.run_schedule_with(&id, None, true) {
                                eprintln!("scheduled prompt {id} failed: {error}");
                            }
                        })
                        .map_err(|error| error.to_string())?;
                }
                _ => runs.push(self.run_schedule_with(&schedule.id, None, true)?),
            }
        }
        Ok(runs)
    }
}
