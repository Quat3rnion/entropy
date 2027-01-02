use super::*;

/// Parse streamed/returned tool call arguments, unwrapping markdown code
/// fences and double-encoded JSON strings that local models sometimes emit.
pub(super) fn parse_arguments(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return json!({});
    }
    let candidate = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|rest| rest.trim().strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);
    match serde_json::from_str::<Value>(candidate) {
        Ok(Value::String(inner)) => {
            let inner_trimmed = inner.trim();
            if inner_trimmed.starts_with('{') && inner_trimmed.ends_with('}') {
                serde_json::from_str::<Value>(inner_trimmed)
                    .ok()
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({ "_raw": raw }))
            } else {
                json!({ "_raw": raw })
            }
        }
        Ok(value) => value,
        Err(_) => json!({ "_raw": raw }),
    }
}

pub(super) fn is_event_stream(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
}

/// Provider items go back only to the provider and model that made them.
pub(super) fn replay_key(provider: &ProviderConfig) -> String {
    format!("{}\n{}", provider.id, provider.model)
}

/// The saved thinking level of the model. Bounded model-only requests keep
/// the provider default.
pub(super) fn effort<'a>(io: &RequestIo<'_>, provider: &'a ProviderConfig) -> Option<&'a str> {
    let level = provider
        .reasoning_effort_for(&provider.model)
        .filter(|_| io.response_limit.is_none());
    // Protocols differ in their lowest and highest values.
    let level = level.map(|level| match (provider.protocol, level) {
        _ if oauth::vendor(provider) == Some(Vendor::Codex) => level,
        (ProviderProtocol::Anthropic, "none" | "minimal") => "low",
        (ProviderProtocol::Gemini, "none") => "minimal",
        (ProviderProtocol::Gemini, "max") => "xhigh",
        _ => level,
    });
    io.effort.replace(level.map(str::to_owned));
    level
}

/// A refusal that names the thinking level parameter, with the provider's own
/// reason.
pub(super) fn effort_refusal(level: &str, body: &[u8], secret: Option<&str>) -> Option<String> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let reason = [&body["error"]["message"], &body["detail"], &body["message"]]
        .into_iter()
        .find_map(Value::as_str)?;
    let param = body["error"]["param"].as_str().unwrap_or_default();
    [
        "reasoning_effort",
        "reasoning.effort",
        "output_config",
        "thinkingLevel",
        "thinking_level",
    ]
    .iter()
    .any(|name| param.contains(name) || reason.contains(name))
    .then(|| {
        let reason: String = redact_error(reason.as_bytes(), secret)
            .chars()
            .take(300)
            .collect();
        format!("HTTP 400: the provider refused the thinking level '{level}': {reason}")
    })
}

/// A refusal that names the context window or prompt length, reduced to a
/// canonical message so the agent loop can compact and retry once without
/// echoing any raw provider error body.
pub(super) fn context_length_refusal(status: u16, body: &[u8]) -> Option<String> {
    if !matches!(status, 400 | 413 | 422) {
        return None;
    }
    let text =
        String::from_utf8_lossy(&body[..body.len().min(ERROR_SNIPPET_BYTES)]).to_ascii_lowercase();
    [
        "context_length_exceeded",
        "maximum context length",
        "prompt is too long",
        "prompt too long",
        "prompt does not fit",
        "input is too long",
        "exceeds the maximum number of tokens",
        "too many tokens",
        "exceed_context_size_error",
        "request too large",
        "token count exceeds",
        "context window exceeded",
        "exceeds context",
    ]
    .iter()
    .any(|marker| text.contains(marker))
    .then(|| format!("HTTP {status}: context_length_exceeded"))
}

#[cfg(test)]
thread_local! {
    pub(super) static AFTER_STATUS_HEADERS: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn request_status_error(
    io: &RequestIo<'_>,
    mut response: reqwest::Response,
    secret: Option<&str>,
) -> ChatModelError {
    let status = response.status().as_u16();
    #[cfg(test)]
    if let Some(hook) = AFTER_STATUS_HEADERS.with_borrow_mut(Option::take) {
        hook();
    }
    // Not a timeout, a conflict or a server or gateway error: after those the
    // request can have run.
    io.refused
        .set(matches!(status, 400..=404 | 413 | 422 | 429));
    let should_retry = retry_stance(response.headers());
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            value
                .parse::<u64>()
                .ok()
                .map(Duration::from_secs)
                .or_else(|| {
                    httpdate::parse_http_date(value)
                        .ok()
                        .map(|date| date.duration_since(SystemTime::now()).unwrap_or_default())
                })
        });
    // Errors may echo credentials or input. Inspect only a short prefix for
    // classification, never include it in the resulting error.
    let mut snippet = io.peeked.take();
    if matches!(status, 400 | 402 | 403 | 413 | 422 | 429) || status >= 500 {
        read_snippet(io, &mut response, &mut snippet);
    }
    let message = format!("HTTP {status}");
    let kind = classify_failure(Some(status), &redact_error(&snippet, secret));
    // An explicit "do not retry" on a 5xx is a hard stop: the request may
    // have run, so the outcome is never re-sent, even before the first
    // event. A plain 500 stays transient and a gateway timeout stays Unknown
    // unless it states a Retry-After, which is carried into the delay below
    // (see classify_failure).
    if status >= 500 && should_retry == Some(false) {
        return ChatModelError::RetryRefused {
            status,
            rejected_before_inference: false,
        };
    }
    // The header forbids another request to this target. It does not hide
    // what the rejection means: quota and credential errors keep their kind,
    // so a fallback can take over or the card blocks with its real reason.
    if should_retry == Some(false)
        && matches!(
            kind,
            FailureKind::Transient | FailureKind::QuotaRateLimited(_) | FailureKind::Permanent
        )
    {
        return ChatModelError::RetryRefused {
            status,
            rejected_before_inference: matches!(kind, FailureKind::QuotaRateLimited(_))
                || matches!(status, 401 | 402 | 429),
        };
    }
    match kind {
        FailureKind::Quota | FailureKind::QuotaRejected => ChatModelError::Quota {
            partial: false,
            rejected_before_inference: kind == FailureKind::QuotaRejected,
        },
        FailureKind::Auth => ChatModelError::Auth(status),
        // A gateway 5xx the client cannot prove did not run (502/504, or a
        // 5xx timeout_error body). Without a stated Retry-After it stays
        // Unknown; with one the delay must not be lost, but the request may
        // still have run: GatewayRetryAfter keeps that uncertainty explicit,
        // so the durable card-run adapter never re-sends it or fails it
        // over, exactly as it treated a plain Unknown. The streaming retry
        // loop, which re-sends only when nothing was received, still reads
        // the delay and refuses a wait beyond the budget.
        FailureKind::Unknown if status >= 500 => match retry_after {
            Some(retry_after) => ChatModelError::GatewayRetryAfter { retry_after },
            None => ChatModelError::Unknown,
        },
        FailureKind::Unknown => ChatModelError::Unknown,
        FailureKind::Policy => ChatModelError::Policy,
        FailureKind::QuotaRateLimited(provider_delay) => ChatModelError::Transient {
            message,
            retry_after: retry_after.max(provider_delay),
            rejected_before_inference: true,
        },
        FailureKind::Transient => ChatModelError::Transient {
            message,
            retry_after,
            rejected_before_inference: matches!(status, 402 | 429),
        },
        FailureKind::Permanent if should_retry == Some(true) => ChatModelError::Transient {
            message,
            retry_after,
            rejected_before_inference: false,
        },
        FailureKind::Permanent => ChatModelError::Http(
            (status == 400)
                .then(|| io.effort.borrow().clone())
                .flatten()
                .and_then(|level| effort_refusal(&level, &snippet, secret))
                .or_else(|| context_length_refusal(status, &snippet))
                .unwrap_or(message),
        ),
    }
}

pub(super) const ERROR_SNIPPET_BYTES: usize = 4096;

pub(super) fn read_snippet(
    io: &RequestIo<'_>,
    response: &mut reqwest::Response,
    snippet: &mut Vec<u8>,
) {
    let _ = io.run_cancellable(|| async {
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while snippet.len() < ERROR_SNIPPET_BYTES {
                let Ok(Some(chunk)) = response.chunk().await else {
                    break;
                };
                snippet.extend_from_slice(
                    &chunk[..chunk.len().min(ERROR_SNIPPET_BYTES - snippet.len())],
                );
            }
        })
        .await;
        Ok(())
    });
}

/// The retry policy saved on one provider: extra attempts after the first and
/// the first backoff step. Unset means one attempt, the same reading every
/// other request path uses.
#[derive(Clone, Copy)]
pub(super) struct RetryPolicy {
    max: u32,
    base: Duration,
}

impl RetryPolicy {
    pub(super) fn of(provider: &ProviderConfig) -> Self {
        Self {
            max: provider.max_retries.unwrap_or(0),
            base: Duration::from_millis(provider.retry_base_delay_ms.unwrap_or(500)),
        }
    }
}

pub(super) fn redact_error(data: &[u8], secret: Option<&str>) -> String {
    let text = String::from_utf8_lossy(&data[..data.len().min(ERROR_SNIPPET_BYTES)]);
    let text = match secret.filter(|secret| !secret.is_empty()) {
        Some(secret) => text.replace(secret, "[redacted]"),
        None => text.into_owned(),
    };
    crate::traces::TraceStore::redact(&text)
}

pub(super) fn stream_failure(error: &Value, data: &str, secret: Option<&str>) -> ChatModelError {
    let status = error["code"]
        .as_u64()
        .and_then(|code| u16::try_from(code).ok())
        .filter(|code| (400..600).contains(code));
    if let Some(message) = context_length_refusal(status.unwrap_or(400), data.as_bytes()) {
        return ChatModelError::Http(message);
    }
    match classify_failure(status, &redact_error(data.as_bytes(), secret)) {
        FailureKind::Quota | FailureKind::QuotaRejected => ChatModelError::Quota {
            partial: true,
            rejected_before_inference: false,
        },
        FailureKind::Policy => ChatModelError::Policy,
        _ => ChatModelError::StreamIncomplete,
    }
}

pub(super) fn retry_delay(
    retry: u32,
    retry_after: Option<Duration>,
    policy: RetryPolicy,
) -> Duration {
    let backoff = crate::chat_model::retry_backoff(policy.base, retry + 1);
    let requested = retry_after.unwrap_or_default();
    requested.max(backoff)
}

pub(super) fn transient_delay(
    error: &ChatModelError,
    retry: u32,
    policy: RetryPolicy,
) -> Option<Duration> {
    if retry >= policy.max {
        return None;
    }
    match error {
        ChatModelError::NotSent => Some(retry_delay(retry, None, policy)),
        ChatModelError::Transient { retry_after, .. }
            if retry_after.is_none_or(|delay| delay <= crate::chat_model::MAX_RETRY_AFTER) =>
        {
            Some(retry_delay(retry, *retry_after, policy))
        }
        _ => None,
    }
}

pub(crate) fn local_recovery_pinned(
    state: &std::path::Path,
    project: &str,
    provider: &ProviderConfig,
) -> bool {
    provider.kind == ProviderKind::Local
        && provider.protocol == ProviderProtocol::OpenAI
        && std::fs::read(state.join("worker-connection-recovery.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, String>>(&bytes).ok())
            .is_some_and(|pins| pins.get(project) == Some(&provider.id))
}

pub(super) fn reconnect_delay(
    error: &ChatModelError,
    output: bool,
    retries: u32,
) -> Option<Duration> {
    if output || !matches!(error, ChatModelError::NotSent) {
        return None;
    }
    let wait = crate::chat_model::retry_backoff(Duration::from_secs(1), retries.saturating_add(1))
        .min(Duration::from_secs(10));
    Some(wait)
}

pub(super) fn wait_for_retry(
    delay: Duration,
    cancellation: Option<&crate::subagents::Cancellation>,
) -> Result<(), AgentError> {
    let deadline = Instant::now() + delay;
    loop {
        if let Some(reason) = cancellation.and_then(|token| token.reason()) {
            return Err(AgentError::Tool(reason.into()));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

/// The longest wait for the first byte of a stream and between two of them. A
/// local server can need long for a large prompt.
pub(super) const STREAM_IDLE: Duration = Duration::from_secs(900);
/// Keep-alive lines reset the idle limit, so a stream has a total limit too.
pub(super) const STREAM_TOTAL: Duration = Duration::from_secs(6 * 3600);
/// The total limit of a maintenance turn, which nothing can stop.
pub(super) const ONE_SHOT_TOTAL: Duration = Duration::from_secs(30 * 60);

/// The client of a streamed reply. A long answer of a slow model needs an idle
/// limit per read and a wide total limit. A configured request timeout stays
/// the limit of the whole request.
pub(super) fn stream_client(
    provider: Option<&ProviderConfig>,
    idle: Duration,
    total: Duration,
) -> reqwest::ClientBuilder {
    let configured = provider
        .and_then(|provider| provider.request_timeout_secs)
        .is_some_and(|secs| secs > 0);
    // `provider_client` puts the configured value in place of the default.
    let builder = provider_client(provider, Duration::from_secs(20), Some(total));
    if configured {
        builder
    } else {
        builder.read_timeout(idle)
    }
}

/// Build a provider HTTP client with the given connect timeout and default
/// whole-request timeout. A provider's `request_timeout_secs` and local-endpoint
/// TLS opt-in are applied on top; a provider that sets neither keeps the
/// defaults, so it is unchanged until configured. Callers that need `no_proxy`
/// apply it to the returned builder. This is the single place every inference
/// path selects its client, so a configured provider is honoured everywhere.
pub(super) fn provider_client(
    provider: Option<&ProviderConfig>,
    connect: Duration,
    default: Option<Duration>,
) -> reqwest::ClientBuilder {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(connect)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never());
    if let Some(default) = default {
        builder = builder.timeout(default);
    }
    if let Some(provider) = provider {
        if let Some(secs) = provider.request_timeout_secs.filter(|secs| *secs > 0) {
            builder = builder.timeout(Duration::from_secs(secs));
        }
        if provider.tls_skip_verify && provider.kind == ProviderKind::Local {
            builder = builder.danger_accept_invalid_certs(true);
        }
    }
    builder
}

// SSE repeats the provider's JSON envelope for each token. Allow up to
// 1 KiB per requested token on average, without relaxing the plain JSON cap.
pub(super) const MODEL_ONLY_STREAM_BYTES: usize = 2 * 1024 * 1024;

/// A synchronous facade for the provider request and its body. Dropping the
/// selected I/O future on Stop closes our stream without abandoning a thread.
pub(super) struct RequestIo<'a> {
    pub(super) response_format: Option<Value>,
    pub(super) runtime: tokio::runtime::Runtime,
    pub(super) client: reqwest::Client,
    pub(super) cancellation: Option<&'a crate::subagents::Cancellation>,
    pub(super) partial_usage: std::cell::RefCell<Option<UsageSample>>,
    pub(super) response_limit: Option<usize>,
    pub(super) stream_limit_hit: std::cell::Cell<bool>,
    pub(super) unexpected_output: std::cell::Cell<bool>,
    /// The last HTTP answer refused the request before a model worked on it.
    pub(super) refused: std::cell::Cell<bool>,
    /// The thinking level of the request in flight.
    pub(super) effort: std::cell::RefCell<Option<String>>,
    /// The provider refused replayed items: leave them out.
    pub(super) no_replay: std::cell::Cell<bool>,
    /// Error text already read from the answer in hand.
    pub(super) peeked: std::cell::RefCell<Vec<u8>>,
    /// The request form and state of the run that sends this request.
    pub(super) wire: std::cell::RefCell<wire::Wire>,
}

impl<'a> RequestIo<'a> {
    /// The shared inference client: the provider's request timeout and
    /// local-endpoint TLS opt-in are applied; unset settings keep the
    /// streaming defaults, so no provider changes behaviour until configured.
    pub(super) fn provider_client_for(provider: Option<&ProviderConfig>) -> reqwest::ClientBuilder {
        stream_client(provider, STREAM_IDLE, STREAM_TOTAL)
    }

    pub(super) fn build(
        cancellation: Option<&'a crate::subagents::Cancellation>,
        client: reqwest::ClientBuilder,
        response_limit: Option<usize>,
    ) -> Result<Self, ChatModelError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| ChatModelError::Http(err.to_string()))?;
        Ok(Self {
            runtime,
            response_format: None,
            client: client.build().map_err(transport_error)?,
            cancellation,
            partial_usage: Default::default(),
            response_limit,
            stream_limit_hit: Default::default(),
            unexpected_output: Default::default(),
            refused: Default::default(),
            effort: Default::default(),
            no_replay: Default::default(),
            peeked: Default::default(),
            wire: Default::default(),
        })
    }

    pub(super) fn run<T, F: Future<Output = Result<T, reqwest::Error>>>(
        &self,
        request: impl FnOnce() -> F,
    ) -> Result<T, ChatModelError> {
        self.run_cancellable(|| async { request().await.map_err(transport_error) })
    }

    pub(super) fn run_send<T, F: Future<Output = Result<T, reqwest::Error>>>(
        &self,
        request: impl FnOnce() -> F,
    ) -> Result<T, ChatModelError> {
        self.runtime.block_on(async {
            let Some(token) = self.cancellation else {
                return request().await.map_err(transport_error);
            };
            // Check cancellation before constructing/polling the send future so
            // an already-cancelled session never starts a new outbound request.
            if let Some(reason) = token.reason() {
                return Err(ChatModelError::Http(reason.into()));
            }
            let mut request = std::pin::pin!(request());
            let mut wake = tokio::time::interval(Duration::from_millis(50));
            poll_fn(|cx| {
                // Once started, poll first so an already-arrived HTTP rejection
                // (e.g. 429) is classified accurately instead of looking like an
                // ambiguous post-send cancellation.
                if let Poll::Ready(result) = request.as_mut().poll(cx) {
                    return Poll::Ready(result.map_err(transport_error));
                }
                if let Some(reason) = token.reason() {
                    return Poll::Ready(Err(ChatModelError::Http(reason.into())));
                }
                // Tick again even when the socket has no new data to wake us.
                while wake.poll_tick(cx).is_ready() {}
                Poll::Pending
            })
            .await
        })
    }

    pub(super) fn run_cancellable<T, F: Future<Output = Result<T, ChatModelError>>>(
        &self,
        request: impl FnOnce() -> F,
    ) -> Result<T, ChatModelError> {
        self.runtime.block_on(async {
            let request = request();
            let Some(token) = self.cancellation else {
                return request.await;
            };
            let mut request = std::pin::pin!(request);
            let mut wake = tokio::time::interval(Duration::from_millis(50));
            poll_fn(|cx| {
                if let Some(reason) = token.reason() {
                    return Poll::Ready(Err(ChatModelError::Http(reason.into())));
                }
                // Tick again even when the socket has no new data to wake us.
                while wake.poll_tick(cx).is_ready() {}
                request.as_mut().poll(cx)
            })
            .await
        })
    }

    pub(super) fn text(&self, mut response: reqwest::Response) -> Result<String, ChatModelError> {
        let Some(limit) = self.response_limit else {
            return self.run(|| response.text());
        };
        let mut raw = Vec::new();
        while let Some(chunk) = self.run(|| response.chunk())? {
            if chunk.len() > limit - raw.len() {
                return Err(ChatModelError::Decode(
                    "Provider response is too large.".into(),
                ));
            }
            raw.extend_from_slice(&chunk);
        }
        String::from_utf8(raw)
            .map_err(|_| ChatModelError::Decode("Provider response is not UTF-8.".into()))
    }

    pub(super) fn reject_output_if(&self, condition: bool) {
        if condition && self.response_limit.is_some() {
            self.unexpected_output.set(true);
        }
    }

    pub(super) fn sse(
        &self,
        response: reqwest::Response,
        on_data: impl FnMut(Option<&str>, &str) -> Result<(), ChatModelError>,
    ) -> Result<bool, ChatModelError> {
        struct ResponseRead<'a, 'b> {
            io: &'a RequestIo<'b>,
            response: reqwest::Response,
            pending: Cursor<Vec<u8>>,
            remaining: usize,
        }
        impl Read for ResponseRead<'_, '_> {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                loop {
                    let read = self.pending.read(buffer)?;
                    if read > 0 || buffer.is_empty() {
                        return Ok(read);
                    }
                    let Some(chunk) = self
                        .io
                        .run(|| self.response.chunk())
                        .map_err(io::Error::other)?
                    else {
                        return Ok(0);
                    };
                    self.remaining = self.remaining.checked_sub(chunk.len()).ok_or_else(|| {
                        // Protocol completion checks otherwise collapse read
                        // failures into a missing completion marker.
                        self.io.stream_limit_hit.set(true);
                        io::Error::other("Provider response is too large.")
                    })?;
                    self.pending = Cursor::new(chunk.to_vec());
                }
            }
        }
        read_sse_lines(
            io::BufReader::new(ResponseRead {
                io: self,
                response,
                pending: Cursor::default(),
                remaining: self
                    .response_limit
                    .map_or(usize::MAX, |_| MODEL_ONLY_STREAM_BYTES),
            }),
            on_data,
        )
    }

    pub(super) fn capture_partial(&self, sample: &UsageSample) {
        self.partial_usage.replace(Some(sample.clone()));
    }
}

const GENERIC_TRANSPORT_ERROR: &str = "could not send or read the provider request";

pub(crate) fn transport_error(err: reqwest::Error) -> ChatModelError {
    // A connect timeout can also satisfy is_connect(). Never treat a
    // timeout as proof that an inference request was not sent.
    if err.is_timeout() {
        ChatModelError::Timeout
    } else if err.is_connect() || err.is_dns() {
        ChatModelError::NotSent
    } else if err.is_request() || err.is_body() {
        // Reqwest's request errors also include a peer that consumed the
        // POST and closed before headers. We cannot prove it did not run.
        ChatModelError::Unknown
    } else {
        ChatModelError::Http(GENERIC_TRANSPORT_ERROR.into())
    }
}

pub(super) fn check_stream(
    end: Result<bool, ChatModelError>,
    protocol_end: bool,
) -> Result<(), ChatModelError> {
    match end {
        Ok(done) if done || protocol_end => Ok(()),
        // Generic mid-stream transport failures from `transport_error`'s
        // fallback arm carry no explicit actionable cause and remain
        // incomplete streams.
        Err(ChatModelError::Http(message)) if message == GENERIC_TRANSPORT_ERROR => {
            Err(ChatModelError::StreamIncomplete)
        }
        // Explicit post-acceptance quota, policy, and HTTP errors (such as
        // streamed context_length_exceeded or cancellation) remain actionable,
        // but cannot authorize another request.
        Err(
            error @ (ChatModelError::Quota { .. }
            | ChatModelError::Policy
            | ChatModelError::Http(_)),
        ) => Err(error),
        _ => Err(ChatModelError::StreamIncomplete),
    }
}

pub(super) fn wait_provider_slot(
    gate: &Arc<ConcurrencyGate>,
    queue: Option<&crate::provider_queue::ProviderQueue>,
    provider: &ProviderConfig,
    check: impl Fn() -> Result<(), AgentError>,
) -> Result<OwnedPermit, AgentError> {
    use crate::concurrency::GateError;
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        check()?;
        match queue.map_or_else(
            || gate.try_acquire_owned(&provider.id).map(Some),
            |queue| queue.try_acquire_unqueued(gate, &provider.id),
        ) {
            Ok(Some(permit)) => return Ok(permit),
            Err(GateError::Busy { max: 0, .. }) => {
                return Err(AgentError::Tool(format!(
                    "Provider {} is paused.",
                    provider.name
                )));
            }
            Ok(None) | Err(GateError::Busy { .. }) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(None) => {
                return Err(AgentError::Tool(format!(
                    "Waiting for the {} provider queue timed out.",
                    provider.name
                )))
            }
            Err(error) => return Err(AgentError::Tool(error.to_string())),
        }
    }
}
