use super::*;

impl crate::controller::Controller {
    /// Validate a completed worker's persisted proof immediately before a
    /// reviewer claim or verdict write. The callback must not do model I/O
    /// or acquire the definition lock again.
    pub(crate) fn with_current_autonomous_review_worker<T>(
        &self,
        admission: &crate::board::review::automation::Admission,
        apply: impl FnOnce() -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        self.with_current_autonomous_review_worker_using(
            admission,
            &CardRunPolicy::default(),
            apply,
        )
    }

    pub(crate) fn with_current_autonomous_review_worker_using<T>(
        &self,
        admission: &crate::board::review::automation::Admission,
        run: &CardRunPolicy,
        apply: impl FnOnce() -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        if admission.manual {
            return self.with_current_manual_review_worker(admission, apply);
        }
        let card = self
            .board
            .card(&admission.card_id)
            .map_err(|error| error.to_string())?;
        if card.project_id != admission.project_id
            || card.owner_profile != admission.implementer.profile_id
        {
            return Ok(None);
        }
        let settings = self
            .board
            .project_settings(&card.project_id)
            .map_err(|error| error.to_string())?;
        let Ok(profile) = self.active_profile(&card.project_id, &card.owner_profile) else {
            return Ok(None);
        };
        let resolve = || {
            if !profile.specialist() {
                if let Some(agent) = &run.agent {
                    return Ok(Some(agent.clone()));
                }
            }
            self.review_worker_agent(&card, &profile)
        };
        let Ok(agent) = resolve() else {
            return Ok(None);
        };
        let routes = implementer_routes(self, &card, &profile, agent.as_ref(), &settings, run)?;
        self.agents.with_definition_bindings(|| {
            if resolve().ok().as_ref() != Some(&agent) {
                return Ok(None);
            }
            let Ok(implementer) =
                implementer_identity(self, &card, &profile, agent.as_ref(), &routes)
            else {
                return Ok(None);
            };
            let Ok((reviewer, definition, binding)) =
                self.bound_auto_review_identity(&card.project_id, &settings)
            else {
                return Ok(None);
            };
            if implementer != admission.implementer
                || reviewer.id != admission.reviewer.profile_id
                || definition.name != admission.reviewer.agent_name
                || definition.scope != admission.reviewer.scope
                || binding != admission.reviewer.fingerprint
                || self
                    .board
                    .autonomous_review_admission(&card.id)
                    .map_err(|error| error.to_string())?
                    .as_ref()
                    != Some(admission)
            {
                return Ok(None);
            }
            let session = self
                .sessions
                .get(&admission.implementer_session)
                .map_err(|error| error.to_string())?;
            if session.as_ref().is_none_or(|session| {
                session.status != SessionStatus::Completed
                    || session.project != card.project_id
                    || session.card_id.as_deref() != Some(card.id.as_str())
                    || session.profile_id != implementer.profile_id
                    || session.agent != implementer.agent_name
                    || session.parent_id.is_some()
            }) {
                return Ok(None);
            }
            let worker = self
                .lifecycle
                .run_for_attempt(&admission.attempt_id)
                .map_err(|error| error.to_string())?;
            if worker.as_ref().is_none_or(|worker| {
                worker.card_id != card.id
                    || !matches!(
                        worker.terminal,
                        Some(TerminalKind::Completed | TerminalKind::Review)
                    )
            }) {
                return Ok(None);
            }
            apply().map(Some)
        })
    }

    /// Validate a manual review admission: the configured reviewer and the
    /// resolved implementer identity must still match the admission exactly,
    /// the exact candidate must still be current, and the run must have a
    /// proper terminal record. There is no bound worker session to verify.
    pub(super) fn with_current_manual_review_worker<T>(
        &self,
        admission: &crate::board::review::automation::Admission,
        apply: impl FnOnce() -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        let card = self
            .board
            .card(&admission.card_id)
            .map_err(|error| error.to_string())?;
        if card.project_id != admission.project_id
            || card.owner_profile != admission.implementer.profile_id
        {
            return Ok(None);
        }
        let settings = self
            .board
            .project_settings(&card.project_id)
            .map_err(|error| error.to_string())?;
        let Ok(profile) = self.active_profile(&card.project_id, &card.owner_profile) else {
            return Ok(None);
        };
        let resolve = || self.review_worker_agent(&card, &profile);
        let Ok(agent) = resolve() else {
            return Ok(None);
        };
        let Ok(routes) = implementer_routes(
            self,
            &card,
            &profile,
            agent.as_ref(),
            &settings,
            &CardRunPolicy::default(),
        ) else {
            return Ok(None);
        };
        self.agents.with_definition_bindings(|| {
            if resolve().ok().as_ref() != Some(&agent) {
                return Ok(None);
            }
            let Ok(implementer) =
                implementer_identity(self, &card, &profile, agent.as_ref(), &routes)
            else {
                return Ok(None);
            };
            let Ok((reviewer, definition, binding)) =
                self.bound_auto_review_identity(&card.project_id, &settings)
            else {
                return Ok(None);
            };
            if implementer != admission.implementer
                || reviewer.id != admission.reviewer.profile_id
                || definition.name != admission.reviewer.agent_name
                || definition.scope != admission.reviewer.scope
                || binding != admission.reviewer.fingerprint
            {
                return Ok(None);
            }
            if !self
                .board
                .manual_review_candidate_current(admission)
                .map_err(|error| error.to_string())?
            {
                return Ok(None);
            }
            apply().map(Some)
        })
    }

    /// Build the exact manual review admission for a card: the configured
    /// reviewer and the resolved owner implementer identity, fenced by the
    /// current policy epoch. The manual path has no bound worker session.
    /// Also returns the resolved reviewer profile and agent so the caller can
    /// run inference against the same exact identity under one fence.
    pub(crate) fn manual_review_admission_for(
        &self,
        card_id: &str,
        attempt_id: &str,
        candidate_revision: &str,
    ) -> Result<
        (
            crate::board::review::automation::Admission,
            crate::profiles::Profile,
            crate::agents::AgentDefinition,
        ),
        String,
    > {
        use crate::board::review::automation::{Admission, Identity};
        let card = self
            .board
            .card(card_id)
            .map_err(|error| error.to_string())?;
        let settings = self
            .board
            .project_settings(&card.project_id)
            .map_err(|error| error.to_string())?;
        let profile = self.active_profile(&card.project_id, &card.owner_profile)?;
        let agent = self.review_worker_agent(&card, &profile)?;
        let routes = implementer_routes(
            self,
            &card,
            &profile,
            agent.as_ref(),
            &settings,
            &CardRunPolicy::default(),
        )?;
        let stamp = self
            .board
            .auto_review_policy_stamp(&card.project_id)
            .map_err(|error| error.to_string())?;
        self.agents.with_definition_bindings(|| {
            if self.review_worker_agent(&card, &profile)? != agent {
                return Err("The implementer configuration changed before the review.".into());
            }
            let implementer = implementer_identity(self, &card, &profile, agent.as_ref(), &routes)?;
            let (reviewer, definition, binding) =
                self.bound_auto_review_identity(&card.project_id, &settings)?;
            let reviewer_identity = Identity {
                profile_id: reviewer.id.clone(),
                agent_name: definition.name.clone(),
                scope: definition.scope.clone(),
                fingerprint: binding,
            };
            if implementer.profile_id == reviewer_identity.profile_id
                || (implementer.scope == reviewer_identity.scope
                    && implementer.agent_name == reviewer_identity.agent_name)
            {
                return Err(
                    "The configured reviewer must be independent from the card owner.".into(),
                );
            }
            let admission = Admission {
                project_id: card.project_id,
                card_id: card.id,
                attempt_id: attempt_id.into(),
                candidate_revision: candidate_revision.into(),
                implementer_session: String::new(),
                implementer,
                reviewer: reviewer_identity,
                work_policy_stamp: stamp,
                manual: true,
            };
            Ok((admission, reviewer, definition))
        })
    }

    pub(super) fn review_worker_agent(
        &self,
        card: &Card,
        profile: &crate::profiles::Profile,
    ) -> Result<Option<crate::agents::AgentDefinition>, String> {
        if profile.specialist() {
            return self.profile_agent(profile).map(Some);
        }
        let worker = self.agents.resolve("worker", &card.project_id)?;
        let override_ = self
            .overrides
            .get(&card.id)
            .map_err(|error| error.to_string())?;
        let planner = override_
            .as_ref()
            .and_then(|row| row.planner_model.as_ref())
            .or_else(|| {
                worker
                    .as_ref()
                    .and_then(|agent| agent.planner_model.as_ref())
            });
        let editor = override_
            .as_ref()
            .and_then(|row| row.editor_model.as_ref())
            .or_else(|| {
                worker
                    .as_ref()
                    .and_then(|agent| agent.editor_model.as_ref())
            });
        Ok(planner.zip(editor).is_some().then_some(worker).flatten())
    }
}

pub(super) struct PhaseRequest<'a> {
    pub(super) role: RunPhase,
    pub(super) target: Option<&'a PhaseTarget>,
    pub(super) draft: Option<&'a Draft>,
    pub(super) editor_after_planner: Option<&'a PhaseTarget>,
}

impl<'a> PhaseRequest<'a> {
    pub(super) fn planner(
        target: Option<&'a PhaseTarget>,
        editor: Option<&'a PhaseTarget>,
    ) -> Self {
        Self {
            role: RunPhase::Planner,
            target,
            draft: None,
            editor_after_planner: editor,
        }
    }

    pub(super) fn editor(target: Option<&'a PhaseTarget>, draft: Option<&'a Draft>) -> Self {
        Self {
            role: RunPhase::Editor,
            target,
            draft,
            editor_after_planner: None,
        }
    }
}

pub(super) enum PhaseError {
    Agent(crate::agent::AgentError),
    Park(Box<PhaseHandoff>),
}

impl From<crate::agent::AgentError> for PhaseError {
    fn from(error: crate::agent::AgentError) -> Self {
        Self::Agent(error)
    }
}

impl From<String> for PhaseError {
    fn from(error: String) -> Self {
        Self::Agent(crate::agent::AgentError::Tool(error))
    }
}

pub(super) fn admit_phase(
    controller: &crate::controller::Controller,
    card: &Card,
    worker: &crate::lifecycle::WorkerRun,
    provider: &str,
    cancellation: &crate::subagents::Cancellation,
    budget_deadline: Option<crate::subagents::Deadline>,
    wait: Duration,
) -> Result<Result<crate::concurrency::OwnedPermit, QueuedItem>, String> {
    let item = controller
        .queue
        .enqueue(provider, "card_phase", &card.id, &card.project_id)?;
    struct Waiter<'a>(&'a crate::provider_queue::ProviderQueue, Option<&'a str>);
    impl Drop for Waiter<'_> {
        fn drop(&mut self) {
            if let Some(id) = self.1 {
                let _ = self.0.remove(id);
            }
        }
    }
    let mut waiter = Waiter(&controller.queue, Some(&item.id));
    let started = std::time::Instant::now();
    let mut heartbeat = started;
    loop {
        if cancellation.stopped() {
            return Err("Session stopped by the operator.".into());
        }
        let now = std::time::Instant::now();
        if let Some(deadline) = budget_deadline.filter(|deadline| deadline.reached()) {
            return Err(deadline.reason.into());
        }
        if controller.queue.is_first(&item)? {
            match controller
                .gate
                .acquire_owned(provider, Duration::from_millis(100))
            {
                Ok(permit) => return Ok(Ok(permit)),
                Err(crate::concurrency::GateError::Busy { .. }) => {}
                Err(err) => return Err(err.to_string()),
            }
        } else {
            std::thread::sleep(Duration::from_millis(100));
        }
        if now.duration_since(started) >= wait {
            waiter.1 = None;
            drop(waiter);
            return Ok(Err(item));
        }
        if now >= heartbeat {
            controller
                .lifecycle
                .heartbeat(&worker.id, "waiting for model phase capacity", None)
                .map_err(|err| err.to_string())?;
            heartbeat = now + Duration::from_secs(2);
        }
    }
}

pub(super) struct ReworkRun<'a> {
    pub(super) admission: &'a Admission,
    pub(super) snapshot: ReworkSnapshot,
    pub(super) checkout: crate::execution::WorktreeGuard,
}

impl crate::controller::Controller {
    pub(crate) fn run_autonomous_review_rework(
        &self,
        admission: &Admission,
    ) -> Result<Option<CardRunOutcome>, String> {
        self.run_autonomous_review_rework_using(admission, &CardRunPolicy::default())
    }

    pub(crate) fn run_autonomous_review_rework_using(
        &self,
        admission: &Admission,
        run: &CardRunPolicy,
    ) -> Result<Option<CardRunOutcome>, String> {
        let err = |e: crate::board::BoardError| e.to_string();
        let Some(snapshot) = self.board.preview_review_rework(admission).map_err(err)? else {
            return Ok(None);
        };
        if snapshot.predecessor != admission.attempt_id {
            let max = self
                .overrides
                .get(&admission.card_id)
                .map_err(|e| e.to_string())?
                .map(|row| row.auto_max_attempts)
                .filter(|n| *n > 0)
                .unwrap_or(3);
            if consecutive_failures(&self.board, &admission.card_id)? >= max {
                return Ok(None);
            }
        }
        if self
            .board
            .active_dispatch_slots(&admission.project_id)
            .map_err(err)?
            >= self.dispatcher.capacity
        {
            return Ok(None);
        }
        let stop = |reason| self.stop_rework(admission, &snapshot, reason);
        if self.on_phone() || self.platform.remote_worker_refusal().is_some() {
            stop("This platform cannot verify an isolated automatic rework.")?;
            return Ok(None);
        }
        if self
            .with_current_autonomous_review_worker_using(admission, run, || Ok(()))?
            .is_none()
        {
            stop("The original implementation or reviewer identity is no longer authorized.")?;
            return Ok(None);
        }
        let settings = self
            .board
            .project_settings(&admission.project_id)
            .map_err(err)?;
        if !settings.auto_dispatch && !settings.auto_triage {
            stop("Project automation is disabled.")?;
            return Ok(None);
        }
        let card = self.board.card(&admission.card_id).map_err(err)?;
        let override_ = self
            .overrides
            .get(&card.id)
            .map_err(|error| error.to_string())?;
        let needs_plan = card.plan.as_ref().map_or_else(
            || {
                override_
                    .as_ref()
                    .and_then(|row| row.plan_mode)
                    .unwrap_or(settings.plan_mode)
            },
            |plan| plan.state != PlanState::Approved,
        );
        if needs_plan {
            stop("The card needs a new approved plan.")?;
            return Ok(None);
        }
        let project = self.board.project(&admission.project_id).map_err(err)?;
        let Some(root) = self.workspace_root(&project)?.filter(|path| path.is_dir()) else {
            stop("The project checkout for this verified candidate is unavailable.")?;
            return Ok(None);
        };
        let opened = (|| {
            let candidate = snapshot.candidate_revision.as_str();
            let reference = format!("refs/entropy/verified/{candidate}");
            if crate::verifier::git(&root, &["rev-parse", "--verify", &reference])? != candidate
                || crate::verifier::git(&root, &["show", "-s", "--format=%P", candidate])?
                    != snapshot.base_revision
            {
                return Err("Candidate reference or ancestry changed.".to_string());
            }
            let scratch = crate::types::scratch_root()
                .join(format!("review-rework-{}", uuid::Uuid::new_v4()));
            let tree = crate::execution::WorktreeGuard::detached_at(&root, scratch, candidate)?;
            if !crate::verifier::git(
                &tree.root,
                &["status", "--porcelain", "--untracked-files=all"],
            )?
            .is_empty()
            {
                return Err("The isolated checkout is not clean.".into());
            }
            Ok(tree)
        })();
        let checkout = match opened {
            Ok(checkout) => checkout,
            Err(_) => {
                stop("The verified predecessor could not be opened exactly.")?;
                return Ok(None);
            }
        };
        let rework = ReworkRun {
            admission,
            snapshot,
            checkout,
        };
        let claimed = RunClaim::default();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_card_stream(
                self,
                &admission.card_id,
                run,
                None,
                Some(&settings),
                Some(&rework),
                true,
                Some(StartSignal::Autonomous(&claimed)),
            )
        }))
        .unwrap_or_else(|payload| {
            Err(crate::card_run_lifecycle::dispatch::panic_evidence(
                payload.as_ref(),
            ))
        });
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                if !claimed.settled.get() {
                    return Err(error);
                }
                let card = self.board.card(&admission.card_id).map_err(err)?;
                return Ok(Some(CardRunOutcome {
                    status: "worker_interrupted".into(),
                    error: Some("The automatic rework worker stopped after reservation.".into()),
                    ..waiting_for_model(&card)
                }));
            }
        };
        Ok((!matches!(
            outcome.status.as_str(),
            "rework_not_started" | "already_running" | "waiting_on_model"
        ))
        .then_some(outcome))
    }
}

pub(crate) struct QueuedPhase {
    pub intent: String,
    pub handoff: PhaseHandoff,
    pub permit: crate::concurrency::OwnedPermit,
    pub inline: bool,
}

/// A run that did not start its model because of kept forge feedback.
pub(super) fn forge_text_outcome(card: &Card, refused: bool) -> CardRunOutcome {
    let (status, error) = if refused {
        (
            "blocked",
            "Forge feedback was refused. The card is blocked.",
        )
    } else {
        (
            "waiting_for_admission",
            "Waiting for the forge to confirm the author of the feedback.",
        )
    };
    CardRunOutcome {
        status: status.into(),
        error: Some(error.into()),
        ..waiting_for_model(card)
    }
}

pub(super) fn waiting_for_model(card: &Card) -> CardRunOutcome {
    CardRunOutcome {
        card_id: card.id.clone(),
        status: "waiting_on_model".into(),
        card_state: CardStatus::Blocked,
        steps: 0,
        checks: json!({"regression":"not_run","base":"not_run"}),
        error: None,
        steps_summary: Vec::new(),
        instructions: Vec::new(),
    }
}

pub(super) fn cancel_queued_phase(
    controller: &crate::controller::Controller,
    card: &Card,
    queued: &QueuedPhase,
    reason: &str,
) -> Result<CardRunOutcome, String> {
    controller
        .board
        .cancel_model_phase(&card.id, &queued.intent, reason)
        .map_err(|err| err.to_string())?;
    controller.queue.remove(&queued.handoff.queue_id)?;
    controller
        .sessions
        .set_status(&queued.handoff.session_id, SessionStatus::Failed)
        .map_err(|err| err.to_string())?;
    // A queued phase keeps its worktree output. This cancellation ends it.
    let enrolled = controller
        .board
        .project(&card.project_id)
        .map_err(|error| error.to_string())
        .and_then(|project| controller.workspace_root(&project));
    if let (Ok(Some((path, ..))), Ok(Some(enrolled))) =
        (controller.forge.worktree_get(&card.id), enrolled)
    {
        drop(card_build_output(
            controller,
            &card.id,
            Path::new(&path),
            &enrolled,
            true,
        ));
    }
    Ok(CardRunOutcome {
        status: "blocked".into(),
        error: Some(reason.into()),
        ..waiting_for_model(card)
    })
}

/// The build output guard of a card worktree. It is inert unless `directory`
/// is the worktree that the controller recorded for this card. Cleanup is
/// best-effort, so a lookup error never changes the run.
pub(super) fn card_build_output(
    controller: &crate::controller::Controller,
    card_id: &str,
    directory: &Path,
    enrolled: &Path,
    card_worktree: bool,
) -> crate::execution::CardBuildOutput {
    let recorded = card_worktree
        .then(|| controller.forge.worktree_get(card_id))
        .and_then(|row| {
            row.map_err(|error| eprintln!("Could not read the card worktree: {error}"))
                .ok()
                .flatten()
        })
        .map(|row| row.0);
    crate::execution::CardBuildOutput::new(directory, recorded.as_deref(), enrolled)
}

pub(super) fn editor_goal(
    goal: &str,
    focus: &BTreeSet<String>,
    plan: &Draft,
) -> (String, BTreeSet<String>) {
    (
        format!("{goal}\n\nChange plan from the planner:\n{}", json!(plan)),
        focus.iter().chain(&plan.files).cloned().collect(),
    )
}

pub(crate) fn resume_phase(
    controller: &crate::controller::Controller,
    card_id: &str,
    queued: QueuedPhase,
) -> Result<CardRunOutcome, String> {
    let autonomous = queued.handoff.autonomous_settings.is_some();
    if autonomous != queued.handoff.autonomous_attempt.is_some()
        || autonomous != queued.handoff.autonomous_route.is_some()
    {
        let card = controller
            .board
            .card(card_id)
            .map_err(|error| error.to_string())?;
        return cancel_queued_phase(
            controller,
            &card,
            &queued,
            "The queued phase does not have a complete autonomous binding.",
        );
    }
    let autonomous_settings = queued.handoff.autonomous_settings.clone();
    run_card_stream(
        controller,
        card_id,
        &Default::default(),
        Some(queued),
        autonomous_settings.as_ref(),
        None,
        false,
        None,
    )
}
