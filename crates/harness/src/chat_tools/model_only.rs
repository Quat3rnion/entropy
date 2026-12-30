use super::*;

/// A single bounded text-only model request with no callbacks or follow-up.
/// The optional cancellation token guards the retry backoff only: a stopped
/// run ends the turn during the wait instead of sleeping through it.
pub(crate) struct ModelOnlyTurn {
    io: RequestIo<'static>,
    cancellation: Option<crate::subagents::Cancellation>,
    pub(crate) reconnect_unsent: bool,
}

#[derive(Debug)]
pub(crate) enum ModelOnlyRequestError {
    Unavailable,
    NotSent,
    RetryDenied,
    SpendingPaused,
    Accounting,
    Rejected(ChatModelError),
    /// The request may have run and was not retried. The category is safe to
    /// display; the provider body, URL, and token never are.
    Uncertain(ModelOnlyFailure, Option<UsageSample>),
}

/// A safe failure category for a request that may have run and was not
/// retried. It never carries the provider body, URL, or token: only the HTTP
/// status number may survive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelOnlyFailure {
    /// The provider answered an HTTP status. 5xx and above may have run
    /// server-side; the body stays hidden.
    HttpStatus(u16),
    /// The client stopped waiting; the request may have completed anyway.
    Timeout,
    /// The response stream ended before its completion marker.
    StreamIncomplete,
    StreamTooLarge,
    /// The response exceeded the size limit or could not be decoded.
    Response,
    /// The reply arrived but its usage could not be settled.
    Accounting,
    /// The failure kind is unknown; the request may have run.
    Unknown,
}

/// The HTTP status a bounded error message starts with, if any. Only the
/// status number survives; the rest of the message is a redacted snippet.
pub(super) fn http_status_prefix(message: &str) -> Option<u16> {
    message
        .strip_prefix("HTTP ")?
        .split(':')
        .next()?
        .trim()
        .parse()
        .ok()
}

/// Map a post-send failure to a safe, displayable category.
pub(super) fn failure_category(error: &ChatModelError) -> ModelOnlyFailure {
    use ChatModelError as C;
    match error {
        C::Timeout => ModelOnlyFailure::Timeout,
        C::Decode(_) => ModelOnlyFailure::Response,
        C::StreamIncomplete => ModelOnlyFailure::StreamIncomplete,
        C::Auth(status) | C::RetryRefused { status, .. } => ModelOnlyFailure::HttpStatus(*status),
        C::Http(message) | C::Transient { message, .. } => http_status_prefix(message)
            .map(ModelOnlyFailure::HttpStatus)
            .unwrap_or(ModelOnlyFailure::Unknown),
        _ => ModelOnlyFailure::Unknown,
    }
}

pub(crate) struct ModelOnlyReply {
    pub(crate) text: Option<String>,
    pub(crate) truncated: bool,
    pub(crate) sample: UsageSample,
    pub(crate) metrics: crate::agent::InferenceMeasurements,
}

pub(crate) enum ModelOnlyTargetError {
    HostedDenied,
    OfflineEndpoint,
    InvalidEndpoint,
    InvalidModel,
}

pub(crate) fn validate_model_only_target(
    provider: &ProviderConfig,
    offline: bool,
    local_only: bool,
) -> Result<(), ModelOnlyTargetError> {
    use ModelOnlyTargetError::*;
    if (offline || local_only) && provider.kind != ProviderKind::Local {
        return Err(HostedDenied);
    }
    let endpoint = provider
        .endpoint
        .as_deref()
        .and_then(|endpoint| Url::parse(endpoint).ok())
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .ok_or(InvalidEndpoint)?;
    let loopback = match endpoint.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    if offline && !loopback {
        return Err(OfflineEndpoint);
    }
    if provider.model.trim().is_empty()
        || provider.model.starts_with("capability:")
        || provider.model.contains(char::is_control)
        || (provider.auth.oauth_preset() == Some("codex") && provider.model == "codex-auto-review")
    {
        return Err(InvalidModel);
    }
    Ok(())
}

impl ModelOnlyTurn {
    pub(crate) fn with_json_schema(mut self, schema: Value) -> Self {
        self.io.response_format = Some(json!({
            "type":"json_schema",
            "json_schema":{"name":"triage_decision","strict":true,"schema":schema}
        }));
        self
    }

    pub(crate) fn new(
        no_proxy: bool,
        provider: &ProviderConfig,
        cancellation: Option<&crate::subagents::Cancellation>,
    ) -> Result<Self, ModelOnlyRequestError> {
        // Local models may need to load weights and finish reasoning before
        // returning text. Wait on the original request, never replay it.
        // Explicit provider timeouts still take precedence.
        let seconds = match provider.kind {
            ProviderKind::Local => 300,
            ProviderKind::Hosted => 45,
        };
        let mut client = provider_client(
            Some(provider),
            Duration::from_secs(5),
            Some(Duration::from_secs(seconds)),
        );
        if no_proxy {
            client = client.no_proxy();
        }
        let io = RequestIo::build(None, client, Some(256 * 1024))
            .map_err(|_| ModelOnlyRequestError::Unavailable)?;
        Ok(Self {
            io,
            cancellation: cancellation.cloned(),
            reconnect_unsent: false,
        })
    }

    /// Return usage but no text for a reply containing unrequested tools or
    /// a non-text stop. Never expose the unrequested calls to the caller.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run(
        self,
        provider: &ProviderConfig,
        secret: Option<&str>,
        system: &str,
        data: String,
        gate: &Arc<ConcurrencyGate>,
        queue: &crate::provider_queue::ProviderQueue,
        mut permit: OwnedPermit,
        send_allowed: impl Fn(bool) -> bool,
        settle_unsent: impl Fn() -> Result<(), AgentError>,
        resume: impl Fn() -> Result<(), AgentError>,
    ) -> Result<ModelOnlyReply, ModelOnlyRequestError> {
        let messages = [
            ModelMessage::System(system.into()),
            ModelMessage::User(data),
        ];
        // This caller owns one durable request intent. Only a connector
        // failure proves that this intent still has not sent a request.
        let mut retries = 0;
        let turn = loop {
            // Admission and re-arm both wait on spending and the ledger.
            // Do not send if the claim or target changed while they waited.
            if !send_allowed(retries > 0) {
                settle_unsent().map_err(|_| ModelOnlyRequestError::Accounting)?;
                return Err(ModelOnlyRequestError::RetryDenied);
            }
            // Only a connector failure (NotSent) is ever re-sent on this
            // path and every other outcome reports as Uncertain, so the
            // provider-output signal has nothing to guard here.
            let mut provider_output = false;
            match converse_with(
                &self.io,
                provider,
                secret,
                &messages,
                &[],
                &mut |_| {},
                &mut provider_output,
            ) {
                Ok(turn) => break turn,
                Err(error @ ChatModelError::NotSent) if !provider_output => {
                    settle_unsent().map_err(|_| ModelOnlyRequestError::Accounting)?;
                    let delay = if self.reconnect_unsent {
                        reconnect_delay(&error, provider_output, retries)
                    } else {
                        transient_delay(&error, retries, RetryPolicy::of(provider))
                    }
                    .ok_or(ModelOnlyRequestError::NotSent)?;
                    drop(permit);
                    // The backoff yields to cancellation: a stop ends the
                    // turn here instead of sleeping through and re-sending.
                    wait_for_retry(delay, self.cancellation.as_ref())
                        .map_err(|_| ModelOnlyRequestError::RetryDenied)?;
                    permit = wait_provider_slot(gate, Some(queue), provider, || {
                        send_allowed(true).then_some(()).ok_or_else(|| {
                            AgentError::Tool("The request is no longer admitted.".into())
                        })
                    })
                    .map_err(|_| ModelOnlyRequestError::RetryDenied)?;
                    if !send_allowed(true) {
                        return Err(ModelOnlyRequestError::RetryDenied);
                    }
                    resume().map_err(|error| match error {
                        AgentError::SpendingPaused(_) => ModelOnlyRequestError::SpendingPaused,
                        _ => ModelOnlyRequestError::Accounting,
                    })?;
                    retries = retries.saturating_add(1);
                }
                Err(error) if error.rejected_before_inference() => {
                    settle_unsent().map_err(|_| ModelOnlyRequestError::Accounting)?;
                    return Err(ModelOnlyRequestError::Rejected(error));
                }
                Err(error) => {
                    let sample = self.io.partial_usage.take().map(|partial| {
                        let mut sample = UsageSample::default();
                        accumulate(&mut sample, &partial, provider.protocol, true);
                        sample
                    });
                    return Err(ModelOnlyRequestError::Uncertain(
                        if self.io.stream_limit_hit.get() {
                            ModelOnlyFailure::StreamTooLarge
                        } else {
                            failure_category(&error)
                        },
                        sample,
                    ));
                }
            }
        };
        let text_only = !self.io.unexpected_output.get() && turn.tool_calls.is_empty();
        let mut sample = UsageSample::default();
        accumulate(&mut sample, &turn.sample, provider.protocol, true);
        Ok(ModelOnlyReply {
            truncated: turn.truncated,
            text: text_only.then_some(turn.text),
            sample,
            metrics: crate::agent::InferenceMeasurements {
                requests: 1,
                reasoning_tokens: turn.reasoning_tokens,
                ttft_ms: turn.ttft_ms,
                ..Default::default()
            },
        })
    }
}
