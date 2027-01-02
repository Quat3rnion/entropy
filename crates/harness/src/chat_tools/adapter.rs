use super::*;

/// What the adapter observed across all turns of one run.
#[derive(Debug, Clone, Default)]
pub struct AdapterRecord {
    /// Answer text of the latest turn: the final answer when the loop ends.
    pub last_text: String,
    /// Reasoning across every turn, in order.
    pub thinking: String,
    pub sample: UsageSample,
    pub turns: usize,
    pub requests: u64,
    pub errors: u64,
    pub reasoning_tokens: u64,
    pub ttft_ms: Option<u64>,
    pub model: String,
    /// Context occupancy at the latest request (not a sum across turns).
    pub context_tokens: u64,
    pub context_estimated: bool,
    /// Times the loop compacted the history during this run.
    pub compactions: u64,
    meter: crate::turn_meter::Reading,
}

/// Where the adapter stores each context measurement.
pub struct ContextSink {
    pub ledger: Arc<crate::usage::UsageLedger>,
    pub scope: String,
    pub scope_id: String,
}

/// A real provider behind the agent loop's `ModelAdapter` trait.
pub struct ProviderAdapter {
    pub(super) connection_recovery: bool,
    initial_route: InferenceRoute,
    active: Mutex<ActiveTarget>,
    fallback: Option<Failover>,
    fixed_target: Option<FixedTarget>,
    inline_drain: bool,
    validate_send: Option<Arc<dyn Fn() -> Result<(), String> + Send + Sync>>,
    record_send: Option<Arc<crate::forge_wait::TextRead>>,
    tools: Vec<Value>,
    events: Option<Mutex<mpsc::Sender<ChatEvent>>>,
    observer: Option<Arc<dyn Fn(ChatEvent) + Send + Sync>>,
    record: Arc<Mutex<AdapterRecord>>,
    context_sink: Option<ContextSink>,
    cancellation: Option<crate::subagents::Cancellation>,
    /// The project's run budget. Only card runs have one.
    run_meter: Option<crate::run_budget::RunMeter>,
    partial: Mutex<String>,
    reply: Mutex<Option<Reply>>,
    /// The request state of this run, for its current target.
    pub(super) wire: Mutex<(String, wire::Wire)>,
    /// The next request ends with a note for that request only.
    note: std::sync::atomic::AtomicBool,
    fallback_notice: Mutex<Option<String>>,
}

pub(super) struct ActiveTarget {
    provider: ProviderConfig,
    credential: crate::provider_config::AdmittedCredential,
    permit: Option<OwnedPermit>,
    inline_queue_head: Option<String>,
    remaining: VecDeque<ModelTarget>,
    usage: Vec<ModelUsage>,
}

pub(crate) struct Failover {
    pub providers: Arc<ProviderStore>,
    pub gate: Arc<ConcurrencyGate>,
    pub queue: Arc<crate::provider_queue::ProviderQueue>,
    pub local_only: bool,
}

pub(super) struct FixedTarget {
    providers: Arc<ProviderStore>,
    gate: Arc<ConcurrencyGate>,
    queue: Arc<crate::provider_queue::ProviderQueue>,
    no_proxy: bool,
}

pub(crate) fn live_project_inference(
    board: &crate::board::Board,
    project: &str,
    expected: &crate::sandbox::ProjectSettings,
) -> Result<(), String> {
    let live = board
        .project_settings(project)
        .map_err(|error| error.to_string())?;
    // Refuse only when the live policy limits where the prompt may go more than
    // the policy this run started with. Loosening is safe, and plan mode is
    // enforced per tool call, so it is not an inference trust boundary.
    if (live.offline && !expected.offline) || (live.local_only && !expected.local_only) {
        return Err("Project inference policy changed; the request was not sent.".into());
    }
    Ok(())
}

pub(super) fn label(provider: &ProviderConfig) -> String {
    format!("{}:{}", provider.name, provider.model)
}

pub(super) fn accumulate(
    sample: &mut UsageSample,
    turn: &UsageSample,
    protocol: ProviderProtocol,
    first: bool,
) {
    sample.cost = if first {
        turn.cost
    } else {
        sample.cost.zip(turn.cost).map(|(a, b)| a + b)
    };
    sample.input_tokens += if protocol == ProviderProtocol::Anthropic {
        turn.input_tokens
    } else {
        turn.input_tokens
            .saturating_sub(turn.cache_read_tokens)
            .saturating_sub(turn.cache_write_tokens)
    };
    sample.output_tokens += turn.output_tokens;
    sample.cache_read_tokens += turn.cache_read_tokens;
    sample.cache_write_tokens += turn.cache_write_tokens;
    sample.latency_ms += turn.latency_ms;
}

pub(super) fn empty_usage(provider: &ProviderConfig) -> ModelUsage {
    ModelUsage {
        provider: provider.clone(),
        sample: UsageSample::default(),
        metrics: Default::default(),
        turns: 0,
    }
}

impl ProviderAdapter {
    pub fn new(
        provider: ProviderConfig,
        secret: Option<String>,
        tools: Vec<Value>,
        events: Option<mpsc::Sender<ChatEvent>>,
    ) -> Self {
        Self::new_admitted(
            provider,
            crate::provider_config::AdmittedCredential::static_access(secret),
            tools,
            events,
        )
    }

    pub(crate) fn new_admitted(
        provider: ProviderConfig,
        credential: crate::provider_config::AdmittedCredential,
        tools: Vec<Value>,
        events: Option<mpsc::Sender<ChatEvent>>,
    ) -> Self {
        let initial_route = Self::route_for(&provider);
        let usage = vec![empty_usage(&provider)];
        let model = label(&provider);
        Self {
            initial_route,
            active: Mutex::new(ActiveTarget {
                provider,
                credential,
                permit: None,
                inline_queue_head: None,
                remaining: VecDeque::new(),
                usage,
            }),
            fallback: None,
            fixed_target: None,
            connection_recovery: false,
            inline_drain: false,
            validate_send: None,
            record_send: None,
            tools,
            events: events.map(Mutex::new),
            record: Arc::new(Mutex::new(AdapterRecord {
                model,
                ..Default::default()
            })),
            context_sink: None,
            cancellation: None,
            run_meter: None,
            partial: Mutex::new(String::new()),
            reply: Mutex::new(None),
            wire: Default::default(),
            note: Default::default(),
            fallback_notice: Default::default(),
            observer: None,
        }
    }

    pub(crate) fn with_failover(
        mut self,
        permit: impl Into<Option<OwnedPermit>>,
        failover: Failover,
        remaining: Vec<ModelTarget>,
    ) -> Self {
        let active = self.active.get_mut().expect("new adapter");
        let mut seen = HashSet::from([(active.provider.id.clone(), active.provider.model.clone())]);
        active.remaining = remaining
            .into_iter()
            .filter(|target| seen.insert((target.provider_id.clone(), target.model.clone())))
            .collect();
        active.permit = permit.into();
        self.fallback = Some(failover);
        self.fixed_target = None;
        self
    }

    pub(crate) fn with_inline_queue_provider(mut self, provider: Option<&str>) -> Self {
        self.inline_drain = provider.is_some();
        if let Some(provider) = provider {
            let active = self.active.get_mut().expect("new adapter");
            active.inline_queue_head = Some(if active.permit.is_some() {
                active.provider.id.clone()
            } else {
                provider.to_owned()
            });
        }
        self
    }

    /// Record a request after all admission checks, before it is sent.
    pub(crate) fn with_send_record(mut self, record: Arc<crate::forge_wait::TextRead>) -> Self {
        self.record_send = Some(record);
        self
    }

    pub(crate) fn with_send_validation(
        mut self,
        validate: impl Fn() -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        self.validate_send = Some(Arc::new(validate));
        self
    }

    pub(crate) fn with_worker_recovery(mut self, state: &std::path::Path, project: &str) -> Self {
        let provider = &self.active.get_mut().expect("new adapter").provider;
        self.connection_recovery =
            self.fixed_target.is_some() && local_recovery_pinned(state, project, provider);
        self
    }

    /// Keep the admitted target and credential for this automatic worker phase.
    /// Reacquire the same provider after a tool yields its slot; do not reload
    /// credentials or switch to a mutable alternate target.
    pub(crate) fn with_fixed_target(
        mut self,
        permit: OwnedPermit,
        providers: Arc<ProviderStore>,
        gate: Arc<ConcurrencyGate>,
        queue: Arc<crate::provider_queue::ProviderQueue>,
        no_proxy: bool,
    ) -> Self {
        let active = self.active.get_mut().expect("new adapter");
        active.remaining.clear();
        active.permit = Some(permit);
        self.fallback = None;
        self.fixed_target = Some(FixedTarget {
            providers,
            gate,
            queue,
            no_proxy,
        });
        self
    }

    pub(crate) fn with_cancellation(
        mut self,
        cancellation: crate::subagents::Cancellation,
    ) -> Self {
        self.cancellation = Some(cancellation);
        self
    }

    /// Apply the project's run budget to this card run.
    pub(crate) fn with_run_meter(mut self, meter: crate::run_budget::RunMeter) -> Self {
        self.run_meter = Some(meter);
        self
    }

    pub(crate) fn with_observer(mut self, observer: Arc<dyn Fn(ChatEvent) + Send + Sync>) -> Self {
        self.observer = Some(observer);
        self
    }

    fn cancelled(&self) -> bool {
        self.cancellation
            .as_ref()
            .is_some_and(|token| token.reason().is_some())
    }

    fn check_cancelled(&self) -> Result<(), AgentError> {
        if let Some(reason) = self.cancellation.as_ref().and_then(|token| token.reason()) {
            return Err(AgentError::Tool(reason.into()));
        }
        Ok(())
    }

    /// Persist each context measurement as the latest snapshot of a scope.
    pub fn with_context_sink(mut self, sink: ContextSink) -> Self {
        self.wire.get_mut().expect("new adapter").1.session =
            Some(wire::session_key(&sink.scope, &sink.scope_id));
        self.context_sink = Some(sink);
        self
    }

    /// The state for a request to `provider`. Another target starts again.
    pub(super) fn wire_for(&self, provider: &ProviderConfig) -> wire::Wire {
        let providers = self
            .fixed_target
            .as_ref()
            .map(|fixed| &fixed.providers)
            .or_else(|| self.fallback.as_ref().map(|failover| &failover.providers));
        let mut state = self.wire.lock().unwrap_or_else(|err| err.into_inner());
        let key = replay_key(provider);
        if state.0 != key {
            state.1 = wire::Wire {
                session: state.1.session.take(),
                one_shot: state.1.one_shot,
                ..Default::default()
            };
            state.0 = key;
        }
        let flags = providers
            .map(|providers| providers.wire_flags(provider))
            .unwrap_or_default();
        state.1.plain |= flags.plain;
        state.1.no_stream_options |= flags.no_stream_options;
        state.1.merge_roles |= flags.merge_roles;
        state.1.output_limit = providers.and_then(|providers| providers.output_limit(provider));
        state.1.clone()
    }

    /// Context window of the configured model, when known.
    pub fn window(&self) -> Option<u64> {
        let active = self.active.lock().ok()?;
        active.provider.context_window(&active.provider.model)
    }

    /// Shared view of the run; read it after the loop returns.
    pub fn record(&self) -> Arc<Mutex<AdapterRecord>> {
        Arc::clone(&self.record)
    }

    /// The loop route for this provider: local providers run on the host.
    pub fn route_for(provider: &ProviderConfig) -> InferenceRoute {
        match provider.kind {
            ProviderKind::Local => InferenceRoute::Local,
            _ => InferenceRoute::Hosted,
        }
    }
}

impl ModelAdapter for ProviderAdapter {
    fn route(&self) -> InferenceRoute {
        self.initial_route
    }

    fn take_partial(&self) -> String {
        self.partial
            .lock()
            .map(|mut text| std::mem::take(&mut *text))
            .unwrap_or_default()
    }

    fn take_reply(&self) -> Option<Reply> {
        self.reply.lock().ok()?.take()
    }

    fn request_note(&self, present: bool) {
        self.note
            .store(present, std::sync::atomic::Ordering::Relaxed);
    }

    fn reply_budget(&self) -> Option<u64> {
        let active = self.active.lock().ok()?;
        Some(self.wire_for(&active.provider).budget(&active.provider))
    }

    fn raise_reply_budget(&self) -> bool {
        let Ok(active) = self.active.lock() else {
            return false;
        };
        let mut wire = self.wire_for(&active.provider);
        let before = wire.budget(&active.provider);
        wire.raised = true;
        // Nothing to raise when the request carries no limit.
        let more = wire.sends_limit(&active.provider) && wire.budget(&active.provider) > before;
        if more {
            if let Ok(mut state) = self.wire.lock() {
                state.1.raised = true;
            }
        }
        more
    }

    fn prompt_size(&self, tokens: usize) {
        if let Ok(mut state) = self.wire.lock() {
            state.1.prompt = tokens as u64;
        }
    }

    fn keeps_meter(&self) -> bool {
        self.active.lock().is_ok_and(|active| {
            active.provider.protocol == ProviderProtocol::Anthropic
                || active.provider.endpoint.as_deref().is_some_and(|endpoint| {
                    wire::takes_cache_marks(endpoint, &active.provider.model)
                        && active
                            .provider
                            .model
                            .trim_start_matches('~')
                            .starts_with("anthropic/")
                })
                || self.wire_for(&active.provider).merge_roles
        })
    }

    fn take_fallback_notice(&self) -> Option<String> {
        self.fallback_notice.lock().ok()?.take()
    }

    fn yield_provider(&self) {
        if let Ok(mut active) = self.active.lock() {
            drop(active.permit.take());
        }
    }

    fn inline_queue_head(&self) -> Option<String> {
        self.active.lock().ok()?.inline_queue_head.clone()
    }

    fn accepts_images(&self) -> bool {
        self.active
            .lock()
            .is_ok_and(|active| active.provider.accepts_images(&active.provider.model))
    }

    fn model_usage(&self) -> Option<Vec<ModelUsage>> {
        self.active.lock().ok().map(|active| active.usage.clone())
    }

    fn context_budget(&self) -> Option<usize> {
        Some(
            self.window()
                .map(|window| (window as usize).saturating_mul(3) / 4)
                .unwrap_or(96_000),
        )
    }

    fn phase_model(&self) -> Option<(String, Option<u64>, usize)> {
        let active = self.active.lock().ok()?;
        let provider = &active.provider;
        let tool_tokens =
            crate::compaction::estimate_tokens(&serde_json::to_string(&self.tools).ok()?);
        Some((
            provider.model.clone(),
            provider.context_window(&provider.model),
            tool_tokens,
        ))
    }

    fn note_compaction(&self) {
        if let Ok(mut record) = self.record.lock() {
            record.compactions += 1;
        }
    }

    fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
        self.infer_with_spending(messages, None)
    }

    fn records_requests(&self) -> bool {
        true
    }

    fn infer_with_spending(
        &self,
        messages: &[ModelMessage],
        spending: Option<&crate::spending::RunSpend<'_>>,
    ) -> Result<ModelResponse, AgentError> {
        let note = self.note.swap(false, std::sync::atomic::Ordering::Relaxed);
        self.check_cancelled()?;
        self.take_partial();
        self.take_reply();
        // Only a card run has a run budget (turns, minutes, cost). Chat and
        // subagents started from chat have no limit of their own; the
        // operator stops them with Stop, and the project spending limits
        // apply as before.
        let mut turn_guard = if let Some(meter) = &self.run_meter {
            let guard = meter.try_reserve_turn().map_err(AgentError::Tool)?;
            if let Some((limit, spending)) = meter.budget.max_cost_usd.zip(spending) {
                if let Err(err) = crate::spending::check_run_cost(spending, limit) {
                    guard.release();
                    return Err(AgentError::Tool(err));
                }
            }
            Some(guard)
        } else {
            None
        };
        let events = self
            .events
            .as_ref()
            .and_then(|sender| sender.lock().ok().map(|sender| sender.clone()));
        let mut sink = |event: ChatEvent| {
            if self.cancelled() {
                return;
            }
            if let ChatEvent::Delta(text) = &event {
                if let Ok(mut partial) = self.partial.lock() {
                    partial.push_str(text);
                }
            }
            if let Some(sender) = &events {
                let _ = sender.send(event.clone());
            }
            if let Some(observer) = &self.observer {
                observer(event);
            }
        };
        let mut active = self
            .active
            .lock()
            .map_err(|err| AgentError::Tool(err.to_string()))?;
        let gate = self
            .fixed_target
            .as_ref()
            .map(|fixed| &fixed.gate)
            .or_else(|| self.fallback.as_ref().map(|failover| &failover.gate));
        let providers = self
            .fixed_target
            .as_ref()
            .map(|fixed| &fixed.providers)
            .or_else(|| self.fallback.as_ref().map(|failover| &failover.providers));
        let queue = self
            .fixed_target
            .as_ref()
            .map(|fixed| fixed.queue.as_ref())
            .or_else(|| {
                self.fallback
                    .as_ref()
                    .map(|failover| failover.queue.as_ref())
            });
        let mut retries = 0;
        let mut retry_budget = crate::chat_model::MAX_RETRY_AFTER;
        // The client carries the admitted target's request timeout and local
        // TLS opt-in, so every provider this loop can reach is honoured. A
        // failover returns ModelSwitched and the run loop re-enters this
        // method, so each target gets its own client; a retry inside one call
        // keeps the same provider and reuses this client.
        let mut client = if self.wire.lock().is_ok_and(|state| state.1.one_shot) {
            stream_client(Some(&active.provider), STREAM_IDLE, ONE_SHOT_TOTAL)
        } else {
            RequestIo::provider_client_for(Some(&active.provider))
        };
        if let Some(fixed) = &self.fixed_target {
            if fixed.no_proxy {
                client = client.no_proxy();
            }
        }
        let io = RequestIo::build(self.cancellation.as_ref(), client, None)
            .map_err(|err| AgentError::Tool(err.to_string()))?;
        let turn = loop {
            let check_retry = || {
                self.check_cancelled()?;
                if let Some(validate) = &self.validate_send {
                    validate().map_err(AgentError::Tool)?;
                }
                Ok(())
            };
            if let Some(gate) = gate.filter(|_| active.permit.is_none()) {
                // This drained item has already claimed the head. Work
                // behind it cannot advance while an inline drain runs it.
                let queue = queue
                    .filter(|_| active.inline_queue_head.as_deref() != Some(&active.provider.id));
                active.permit = Some(wait_provider_slot(
                    gate,
                    queue,
                    &active.provider,
                    check_retry,
                )?);
                if self.inline_drain {
                    active.inline_queue_head = Some(active.provider.id.clone());
                }
            }
            let request_id = spending.map(|s| s.begin(&active.provider)).transpose()?;
            // Spending admission can wait for the ledger. Check the live
            // binding after that wait and never replace the admitted secret.
            let admitted = check_retry().and_then(|()| {
                if let Some(providers) = providers {
                    let ActiveTarget {
                        provider,
                        credential,
                        ..
                    } = &mut *active;
                    providers
                        .revalidate_model_credential(provider, credential)
                        .map_err(|error| AgentError::Tool(error.to_string()))?;
                }
                // An OAuth refresh can wait on the authentication service.
                check_retry()?;
                match &self.record_send {
                    Some(record) => record.sending().map_err(AgentError::Tool),
                    None => Ok(()),
                }
            });
            if let Err(error) = admitted {
                drop(active.permit.take());
                if let Some((spending, id)) = spending.zip(request_id.as_deref()) {
                    spending.finish_without_charge(id)?;
                }
                return Err(error);
            }
            let record = |sample: &UsageSample, metrics: crate::agent::InferenceMeasurements| {
                if let Some((spending, id)) = spending.zip(request_id.as_deref()) {
                    let mut normalized = UsageSample::default();
                    accumulate(&mut normalized, sample, active.provider.protocol, true);
                    spending.finish(id, &normalized, metrics)?;
                }
                Ok::<_, AgentError>(())
            };
            let started = Instant::now();
            io.partial_usage.take();
            io.refused.set(false);
            // The retry arms below (transient_delay) only re-send a NotSent
            // connector failure or a Transient HTTP error, both decided
            // before any provider output exists, so the provider-output
            // signal has nothing to guard here.
            let mut provider_output = false;
            let mut state = self.wire_for(&active.provider);
            state.note = note;
            io.no_replay.set(state.replay_refused);
            io.wire.replace(state);
            let answer = converse_with(
                &io,
                &active.provider,
                active.credential.access.as_deref(),
                messages,
                &self.tools,
                &mut sink,
                &mut provider_output,
            );
            if let Ok(mut state) = self.wire.lock() {
                let mut next = io.wire.take();
                next.replay_refused = io.no_replay.get();
                state.1 = next;
                // A final answer ends the turn and its sticky routing.
                if answer.as_ref().is_ok_and(|turn| {
                    turn.tool_calls.is_empty()
                        && !turn.truncated
                        && !turn.text.is_empty()
                        && turn.stop == StopKind::Final
                }) {
                    state.1.turn_state = None;
                }
                if answer.as_ref().is_ok_and(|turn| !turn.truncated) {
                    state.1.raised = false;
                }
                // Keep what was learned for later turns, and report it once.
                let field = state.1.refused.take();
                let (plain, no_stream_options, merge_roles) = (
                    state.1.plain,
                    state.1.no_stream_options,
                    state.1.merge_roles,
                );
                let learned = providers.zip(field).filter(|_| answer.is_ok());
                if let Some((providers, field)) = learned {
                    let notice = providers.learn_wire_flags(
                        &active.provider,
                        &field,
                        plain,
                        no_stream_options,
                        merge_roles,
                    );
                    if let (Some(notice), Ok(mut slot)) = (notice, self.fallback_notice.lock()) {
                        *slot = Some(notice);
                    }
                }
            }
            if let Some(record) = &self.record_send {
                record.answered(matches!(
                    &answer,
                    Err(error) if io.refused.get()
                        || matches!(
                            error,
                            ChatModelError::NotSent
                                | ChatModelError::MissingEndpoint
                                | ChatModelError::MissingModel
                                | ChatModelError::NoCredential(_)
                        )
                ));
            }
            match answer {
                Ok(turn) => {
                    record(
                        &turn.sample,
                        crate::agent::InferenceMeasurements {
                            requests: 1,
                            reasoning_tokens: turn.reasoning_tokens,
                            ttft_ms: turn.ttft_ms,
                            ..Default::default()
                        },
                    )?;
                    break turn;
                }
                Err(error) if self.cancelled() && !error.rejected_before_inference() => {
                    let latency = (started.elapsed().as_millis() as u64).max(1);
                    let mut partial = io.partial_usage.take().unwrap_or_default();
                    let estimated = partial.input_tokens == 0
                        && partial.cache_read_tokens == 0
                        && partial.cache_write_tokens == 0;
                    if estimated {
                        let prompt = messages.iter().map(message_tokens).sum::<usize>()
                            + crate::compaction::estimate_tokens(
                                &serde_json::to_string(&self.tools).unwrap_or_default(),
                            );
                        partial.input_tokens = prompt as u64;
                    }
                    partial.latency_ms = latency;
                    record(
                        &partial,
                        crate::agent::InferenceMeasurements {
                            requests: 1,
                            errors: 1,
                            estimated,
                            ..Default::default()
                        },
                    )?;
                    let protocol = active.provider.protocol;
                    let usage = active.usage.last_mut().expect("active model usage");
                    usage.metrics.requests += 1;
                    usage.metrics.errors += 1;
                    usage.metrics.estimated |= estimated;
                    accumulate(&mut usage.sample, &partial, protocol, usage.turns == 0);
                    usage.turns += 1;
                    if let Ok(mut record) = self.record.lock() {
                        let first_request = record.turns == 0;
                        record.requests += 1;
                        record.errors += 1;
                        accumulate(&mut record.sample, &partial, protocol, first_request);
                        record.turns += 1;
                    }
                    if let Some(guard) = turn_guard.take() {
                        guard.commit();
                    }
                    drop(active.permit.take());
                    return Err(AgentError::Tool(
                        self.cancellation
                            .as_ref()
                            .and_then(|token| token.reason())
                            .unwrap_or("interrupted by the operator")
                            .into(),
                    ));
                }
                Err(error) => {
                    let latency = (started.elapsed().as_millis() as u64).max(1);
                    let mut sample = io.partial_usage.take().unwrap_or_default();
                    if error.rejected_before_inference() {
                        sample.cost = Some(0.0);
                    }
                    sample.latency_ms = latency;
                    record(
                        &sample,
                        crate::agent::InferenceMeasurements {
                            requests: 1,
                            errors: 1,
                            ..Default::default()
                        },
                    )?;
                    let protocol = active.provider.protocol;
                    let usage = active.usage.last_mut().expect("active model usage");
                    usage.metrics.requests += 1;
                    usage.metrics.errors += 1;
                    if sample.input_tokens != 0
                        || sample.output_tokens != 0
                        || sample.cache_read_tokens != 0
                        || sample.cache_write_tokens != 0
                        || sample.cost.is_some_and(|cost| cost != 0.0)
                    {
                        accumulate(&mut usage.sample, &sample, protocol, usage.turns == 0);
                        usage.turns += 1;
                    } else {
                        usage.sample.latency_ms += latency;
                    }
                    if let Ok(mut record) = self.record.lock() {
                        record.requests += 1;
                        record.errors += 1;
                        record.sample.latency_ms += latency;
                    }
                    let delay = if self.connection_recovery {
                        // This opt-in replaces, rather than extends, general
                        // retries. A response or ambiguous send is terminal.
                        reconnect_delay(&error, provider_output, retries)
                    } else {
                        transient_delay(&error, retries, RetryPolicy::of(&active.provider))
                            .filter(|delay| *delay <= retry_budget)
                    };
                    if let Some(delay) = delay {
                        drop(active.permit.take());
                        wait_for_retry(delay, self.cancellation.as_ref())?;
                        if !self.connection_recovery {
                            retry_budget -= delay;
                        }
                        retries = retries.saturating_add(1);
                        // Each request, including a retry, passes through
                        // spending admission and gets its own usage intent.
                        continue;
                    }
                    if let Some(failover) = self.fallback.as_ref().filter(|_| {
                        matches!(
                            error,
                            ChatModelError::Transient { .. }
                                | ChatModelError::NotSent
                                | ChatModelError::Quota { partial: false, .. }
                                | ChatModelError::Auth(_)
                                | ChatModelError::RetryRefused {
                                    rejected_before_inference: true,
                                    ..
                                }
                        )
                    }) {
                        // Release A before acquiring B, including when the
                        // next model uses the same provider's only slot.
                        drop(active.permit.take());
                        // The allowed route was resolved under a policy
                        // snapshot. Do not use it if the live policy changed.
                        check_retry()?;
                        let images = messages
                            .iter()
                            .any(|message| matches!(message, ModelMessage::UserImages { .. }));
                        while let Some(target) = active.remaining.pop_front() {
                            let Ok(Some(mut provider)) =
                                failover.providers.get(&target.provider_id)
                            else {
                                continue;
                            };
                            provider.model = target.model;
                            if !provider.enabled
                                || !provider
                                    .endpoint
                                    .as_deref()
                                    .is_some_and(|url| !url.trim().is_empty())
                                || (failover.local_only && provider.kind != ProviderKind::Local)
                                || (images && !provider.accepts_images(&provider.model))
                            {
                                continue;
                            }
                            let Ok(credential) =
                                failover.providers.admit_model_credential(&provider, true)
                            else {
                                continue;
                            };
                            if provider.auth != crate::provider_config::AuthSource::None
                                && !credential
                                    .access
                                    .as_deref()
                                    .is_some_and(|secret| !secret.trim().is_empty())
                            {
                                continue;
                            }
                            let permit =
                                if active.inline_queue_head.as_deref() == Some(&provider.id) {
                                    failover.gate.try_acquire_owned(&provider.id).map(Some)
                                } else {
                                    failover
                                        .queue
                                        .try_acquire_unqueued(&failover.gate, &provider.id)
                                };
                            let Ok(Some(permit)) = permit else {
                                continue;
                            };
                            check_retry()?;
                            let from = label(&active.provider);
                            let to = label(&provider);
                            let reason = error.to_string();
                            active.usage.push(empty_usage(&provider));
                            active.provider = provider;
                            active.credential = credential;
                            active.permit = Some(permit);
                            if self.inline_drain {
                                active.inline_queue_head = Some(active.provider.id.clone());
                            }
                            if let Ok(mut record) = self.record.lock() {
                                record.model = to.clone();
                            }
                            if let Some(guard) = turn_guard.take() {
                                guard.release();
                            }
                            return Ok(ModelResponse::ModelSwitched { from, to, reason });
                        }
                    }
                    if error.rejected_before_inference() {
                        if let Some(guard) = turn_guard.take() {
                            guard.release();
                        }
                    }
                    let provider = &active.provider;
                    let target = format!("Provider {} model {}", provider.name, provider.model);
                    return Err(match error {
                        ChatModelError::Quota { .. } => AgentError::ProviderQuota(format!(
                            "{target}: usage or billing limit reached; add credit, check your plan, or choose another model."
                        )),
                        ChatModelError::NotSent => AgentError::Tool(format!(
                            "{target}: the server is not reachable ({} connection attempts). Start the server or correct the provider address, then unblock the card or send the message again.",
                            retries.saturating_add(1)
                        )),
                        ChatModelError::Transient { .. } => {
                            AgentError::Tool(format!(
                                "{target}: temporary failure after {} attempts ({error}).",
                                retries.saturating_add(1)
                            ))
                        }
                        _ => AgentError::Tool(format!("{target}: {error}")),
                    });
                }
            }
        };
        let protocol = active.provider.protocol;
        let window = active.provider.context_window(&active.provider.model);
        let usage = active.usage.last_mut().expect("active model usage");
        if usage.turns == 0 {
            usage.metrics.ttft_ms = turn.ttft_ms;
        }
        usage.metrics.requests += 1;
        usage.metrics.reasoning_tokens += turn.reasoning_tokens;
        accumulate(&mut usage.sample, &turn.sample, protocol, usage.turns == 0);
        usage.turns += 1;
        // Context occupancy of this request. Providers that report usage give
        // the real prompt size; otherwise count locally and say so.
        let (context_tokens, estimated) = if turn.sample.input_tokens > 0
            || turn.sample.output_tokens > 0
            || turn.sample.cache_read_tokens > 0
            || turn.sample.cache_write_tokens > 0
        {
            (
                // OpenAI's prompt_tokens already include cached tokens;
                // Anthropic reports cache reads apart from input_tokens.
                turn.sample.input_tokens
                    + if protocol == ProviderProtocol::Anthropic {
                        turn.sample.cache_read_tokens + turn.sample.cache_write_tokens
                    } else {
                        0
                    }
                    + turn.sample.output_tokens,
                false,
            )
        } else {
            let prompt: usize = messages.iter().map(message_tokens).sum::<usize>()
                + crate::compaction::estimate_tokens(
                    &serde_json::to_string(&self.tools).unwrap_or_default(),
                );
            let reply = crate::compaction::estimate_tokens(&turn.text)
                + crate::compaction::estimate_tokens(
                    &serde_json::to_string(&turn.tool_calls).unwrap_or_default(),
                );
            ((prompt + reply) as u64, true)
        };
        let compactions;
        {
            let mut record = self
                .record
                .lock()
                .map_err(|err| AgentError::Tool(err.to_string()))?;
            record.context_tokens = context_tokens;
            record.context_estimated = estimated;
            compactions = record.compactions;
        }
        sink(ChatEvent::Context {
            tokens: context_tokens,
            window,
            estimated,
            compactions,
        });
        if let Some(target) = &self.context_sink {
            let _ = target
                .ledger
                .record_context(&crate::usage::ContextSnapshot {
                    scope: target.scope.clone(),
                    scope_id: target.scope_id.clone(),
                    model: active.provider.model.clone(),
                    tokens: context_tokens,
                    window,
                    estimated,
                    compactions,
                    recorded_at: chrono::Utc::now(),
                });
        }
        {
            let mut record = self
                .record
                .lock()
                .map_err(|err| AgentError::Tool(err.to_string()))?;
            record.last_text = turn.text.clone();
            if !turn.thinking.is_empty() {
                if !record.thinking.is_empty() {
                    record.thinking.push_str("\n\n");
                }
                record.thinking.push_str(&turn.thinking);
            }
            let first_request = record.turns == 0;
            if first_request {
                record.ttft_ms = turn.ttft_ms;
            }
            record.requests += 1;
            record.reasoning_tokens += turn.reasoning_tokens;
            accumulate(&mut record.sample, &turn.sample, protocol, first_request);
            let sum = |prior: Option<u64>, value: u64, reported: bool| {
                if reported {
                    if first_request {
                        Some(value)
                    } else {
                        prior.map(|n| n.saturating_add(value))
                    }
                } else {
                    None
                }
            };
            let input = if protocol == ProviderProtocol::Anthropic {
                turn.sample
                    .input_tokens
                    .saturating_add(turn.sample.cache_read_tokens)
                    .saturating_add(turn.sample.cache_write_tokens)
            } else {
                turn.sample.input_tokens
            };
            record.meter = crate::turn_meter::Reading {
                context: Some(context_tokens),
                estimated,
                window,
                input: sum(record.meter.input, input, turn.reported.input),
                cached: sum(
                    record.meter.cached,
                    turn.sample.cache_read_tokens,
                    turn.reported.cached,
                ),
                output: sum(
                    record.meter.output,
                    turn.sample.output_tokens,
                    turn.reported.output,
                ),
                cost: record.sample.cost,
            };
            record.turns += 1;
            if let Some(guard) = turn_guard.take() {
                guard.commit();
            }
        }
        if let Ok(mut reply) = self.reply.lock() {
            *reply = (!turn.truncated).then_some(Reply {
                stop: turn.stop,
                ..turn.reply
            });
        }
        // A provider token-limit stop is never a usable answer: report it
        // as truncated with the partial text, after the same usage and
        // spending accounting as any other completed turn.
        Ok(if turn.truncated {
            ModelResponse::Truncated(turn.text)
        } else if turn.tool_calls.is_empty() {
            ModelResponse::Text(turn.text)
        } else {
            ModelResponse::ToolCalls(turn.tool_calls)
        })
    }

    fn sample(&self) -> UsageSample {
        self.record
            .lock()
            .map(|record| record.sample.clone())
            .unwrap_or_default()
    }

    fn meter_reading(&self) -> crate::turn_meter::Reading {
        self.record
            .lock()
            .map(|record| record.meter)
            .unwrap_or_default()
    }
}
