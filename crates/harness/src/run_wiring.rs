//! Session and controller services fixed for a run phase.

use crate::agent::RunOptions;
use crate::controller::Controller;
use crate::effect::EffectLedger;
use crate::lifecycle::Lifecycle;
use crate::model_routing::RunPhase;
use crate::plugin_api::PluginStore;
use crate::provider_config::ProviderStore;
use crate::sessions::SessionRegistry;
use crate::tools::InteractionContext;
use crate::traces::TraceStore;
use crate::usage::{UsageKind, UsageLedger};
use std::time::Duration;

/// Terminal status proposed by the agent adapter, not an effect or receipt.
#[derive(Default)]
pub(crate) struct PhaseStatus {
    pub session: Option<crate::sessions::SessionStatus>,
    pub worker: Option<crate::lifecycle::TerminalKind>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct RunWiring<'a> {
    /// Set only for an implementation phase. A cited no-change claim
    /// goes to the operator, never to automatic verification or approval.
    pub no_change: Option<&'a std::sync::Mutex<Option<String>>>,
    pub acceptance_checks: &'a [String],
    /// A command that the operator approved ran for this run before it started.
    pub commands_ran: bool,
    pub sessions: Option<&'a SessionRegistry>,
    pub session_id: Option<&'a str>,
    pub traces: Option<&'a TraceStore>,
    pub usage: Option<&'a UsageLedger>,
    pub usage_kind: UsageKind,
    pub usage_session_id: Option<&'a str>,
    pub effects: Option<&'a EffectLedger>,
    pub lifecycle: Option<&'a Lifecycle>,
    pub run_id: Option<&'a str>,
    pub card_attempt: Option<&'a str>,
    pub providers: Option<&'a ProviderStore>,
    pub plugins: Option<&'a PluginStore>,
    pub interactions: Option<InteractionContext<'a>>,
    pub approval_wait: Option<Duration>,
    pub interaction_wait: Option<Duration>,
    pub phase: Option<RunPhase>,
    pub defer_terminal_handoff: bool,
    pub(crate) phase_status: Option<&'a std::sync::Mutex<PhaseStatus>>,
}

impl<'a> RunWiring<'a> {
    fn controller(
        c: &'a Controller,
        card_id: Option<&'a str>,
        session_id: Option<&'a str>,
    ) -> Self {
        Self {
            sessions: session_id.map(|_| c.sessions.as_ref()),
            session_id,
            usage: Some(&c.usage),
            interactions: Some(InteractionContext {
                controller: c,
                card_id,
                session_id,
            }),
            ..Self::default()
        }
    }

    pub(crate) fn chat(
        c: &'a Controller,
        session_id: Option<&'a str>,
        kind: UsageKind,
        usage_id: &'a str,
    ) -> Self {
        Self {
            traces: Some(&c.traces),
            plugins: Some(&c.plugins),
            usage_kind: kind,
            usage_session_id: Some(usage_id),
            interaction_wait: c.interaction_wait,
            ..Self::controller(c, None, session_id)
        }
    }

    pub(crate) fn card(
        c: &'a Controller,
        card_id: &'a str,
        session_id: &'a str,
        worker: &'a crate::lifecycle::WorkerRun,
        phase: Option<RunPhase>,
        wait: Option<Duration>,
        comparing: bool,
        phase_status: Option<&'a std::sync::Mutex<PhaseStatus>>,
    ) -> Self {
        Self {
            lifecycle: Some(&c.lifecycle),
            run_id: Some(&worker.id),
            card_attempt: Some(&worker.attempt_id),
            phase,
            providers: Some(&c.providers),
            traces: Some(&c.traces),
            effects: Some(&c.effects),
            plugins: Some(&c.plugins),
            usage_kind: UsageKind::Card,
            approval_wait: wait,
            interaction_wait: wait.or(c.interaction_wait),
            defer_terminal_handoff: comparing,
            phase_status,
            ..Self::controller(c, Some(card_id), Some(session_id))
        }
    }

    pub(crate) fn recipe_step(
        c: &'a Controller,
        card_id: &'a str,
        session_id: &'a str,
        worker: &'a crate::lifecycle::WorkerRun,
        phase: Option<RunPhase>,
    ) -> Self {
        Self {
            lifecycle: Some(&c.lifecycle),
            run_id: Some(&worker.id),
            card_attempt: Some(&worker.attempt_id),
            phase,
            providers: Some(&c.providers),
            plugins: Some(&c.plugins),
            effects: Some(&c.effects),
            usage_kind: UsageKind::Card,
            defer_terminal_handoff: true,
            ..Self::controller(c, Some(card_id), Some(session_id))
        }
    }

    pub(crate) fn child(
        self,
        c: &'a Controller,
        card_id: Option<&'a str>,
        session_id: &'a str,
    ) -> Self {
        Self {
            plugins: Some(&c.plugins),
            traces: Some(&c.traces),
            usage_kind: UsageKind::Subagent,
            approval_wait: self.approval_wait,
            interaction_wait: self.interaction_wait,
            ..Self::controller(c, card_id, Some(session_id))
        }
    }

    pub(crate) fn standalone(options: &RunOptions<'a>) -> Self {
        Self {
            no_change: None,
            acceptance_checks: &[],
            commands_ran: false,
            sessions: options.sessions,
            session_id: options.session_id,
            traces: options.traces,
            usage: options.usage,
            usage_kind: options.usage_kind,
            usage_session_id: options.usage_session_id,
            effects: options.effects,
            lifecycle: options.lifecycle,
            run_id: options.run_id,
            card_attempt: options.card_attempt,
            providers: options.providers,
            plugins: options.plugins,
            interactions: options.interactions,
            approval_wait: options.approval_wait,
            interaction_wait: options.interaction_wait,
            phase: options.phase,
            defer_terminal_handoff: options.defer_terminal_handoff,
            phase_status: None,
        }
    }
}
