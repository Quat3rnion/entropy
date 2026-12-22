//! M6.1: one scoped model-only turn for an approved experiment agent task.
//!
//! The parent reserves the full remaining budget under the card cap before
//! each call. Failures split into two classes. Errors that may have sent or
//! charged an inference request start with the literal `unknown:` prefix;
//! the parent retains the full reservation and fences on them. Every other
//! error is known unsent: the connector proved no request, or the turn was
//! refused before any effect. Errors carry no provider body, URL or
//! credential: they are static text.
//!
//! The turn never re-routes, falls back, sends native tools, follows
//! redirections, retries, or resolves OAuth or provider secrets: the caller
//! supplies the scoped configuration and credential. No inherited provider
//! setting rides along: custom headers are cleared (even for credential
//! scope none) and an insecure TLS bypass is refused.
//!
//! A successful turn charges at least the reserved worst case, unless the
//! provider supplied a definitive cost; any measured overage is kept. Local
//! inference is free only under an explicit free price override.

use crate::agent::{AgentError, InferenceMeasurements};
use crate::chat_tools::{
    validate_model_only_target, ModelOnlyRequestError, ModelOnlyTargetError, ModelOnlyTurn,
};
use crate::concurrency::GateError;
use crate::controller::Controller;
use crate::pricing::Price;
use crate::provider_config::{AuthSource, ProviderConfig, ProviderKind, ProviderProtocol};
use crate::spending::RunSpend;
use crate::usage::{UsageDetails, UsageKind};

/// The output cap every model-only request carries. This must stay equal to
/// the limit `chat_tools::ModelOnlyTurn` enforces on the wire.
const MAX_OUTPUT_TOKENS: u64 = 2048;

/// Allow for the system and user framing in addition to the UTF-8 data.
const FRAMING_TOKENS: usize = 128;

pub(super) fn turn(
    c: &Controller,
    project: &str,
    card: &str,
    task: &str,
    provider: &ProviderConfig,
    secret: Option<&str>,
    system: &str,
    data: String,
    seconds: u32,
    remaining_micros: u64,
    allowed: &dyn Fn() -> bool,
) -> Result<(String, u64), String> {
    // Scope: one raw OpenAI or Anthropic turn, a single attempt, no sign-in.
    if seconds == 0 {
        return Err("The scoped turn has no time budget.".into());
    }
    if !matches!(
        provider.protocol,
        ProviderProtocol::OpenAI | ProviderProtocol::Anthropic
    ) {
        return Err("The scoped turn requires an OpenAI or Anthropic protocol.".into());
    }
    if provider.auth.oauth_preset().is_some() {
        return Err("The scoped turn cannot use a provider sign-in.".into());
    }
    let secret = secret.filter(|value| !value.trim().is_empty());
    if !matches!(provider.auth, AuthSource::None) && secret.is_none() {
        return Err("The scoped model credential is not available.".into());
    }
    // An inherited TLS verification bypass would carry the scoped credential
    // and reply over an unverified endpoint: refuse it before any effect.
    if provider.tls_skip_verify {
        return Err("The scoped turn cannot use a provider that skips TLS verification.".into());
    }

    // Project policy, then the scoped target: the caller's time budget and
    // one attempt, never the operator's timeout or retry settings.
    let settings = c
        .board
        .project_settings(project)
        .map_err(|_| "The project model settings could not be read.".to_string())?;
    let restricted = settings.offline || settings.local_only;
    let scoped = ProviderConfig {
        request_timeout_secs: Some(u64::from(seconds)),
        max_retries: Some(0),
        // A scoped turn sends only what the caller scoped: the provider's
        // custom headers (x-api-key, Cookie, ...) can carry the operator's
        // own auth and must never ride along, including when the credential
        // scope is none.
        headers: Default::default(),
        ..provider.clone()
    };
    validate_model_only_target(&scoped, settings.offline, settings.local_only).map_err(
        |error| match error {
            ModelOnlyTargetError::HostedDenied => {
                "The project policy does not allow hosted model inference.".to_string()
            }
            ModelOnlyTargetError::OfflineEndpoint => {
                "Offline model inference requires a local loopback endpoint.".to_string()
            }
            ModelOnlyTargetError::InvalidEndpoint => {
                "The model needs a valid HTTP endpoint.".to_string()
            }
            ModelOnlyTargetError::InvalidModel => {
                "Select a text model for the scoped turn.".to_string()
            }
        },
    )?;

    // The caller must still hold the task before any durable effect.
    if !allowed() {
        return Err("The scoped turn no longer meets its conditions.".into());
    }

    // Pricing: a model without a price can never be budget-checked, and an
    // unpriced local model is never silently free. Local inference runs free
    // only when an override marks it explicitly free; its zero rates then
    // price the worst case as zero below.
    let overrides = c.pricing.overrides()?;
    let price = c
        .pricing
        .lookup(&overrides, &scoped.id, Some(&scoped), &scoped.model);
    if !price.priced {
        return Err(if provider.kind == ProviderKind::Local {
            "The local model has no price. Add a price override or mark the model free before running the turn."
        } else {
            "The hosted model has no price. Add a price override before running the turn."
        }
        .into());
    }

    // Preflight: the worst case — a conservative prompt bound plus the full
    // output cap at the highest applicable rates — must fit the reservation.
    // Compaction uses an average token estimate. Admission instead budgets
    // for a byte-level tokenizer with no merges, including whitespace. An
    // explicitly free override has zero rates, so its worst case is zero.
    let prompt_bound = system
        .len()
        .saturating_add(data.len())
        .saturating_add(FRAMING_TOKENS);
    let worst = match worst_case_micros(prompt_bound as u64, price.price.as_ref()) {
        Some(worst) => worst,
        None => return Err("The model price cannot be used for a budget check.".into()),
    };
    if worst > remaining_micros {
        return Err("The remaining model budget cannot cover the worst case for this turn.".into());
    }

    // The existing global protections: the concurrency gate, the durable
    // request intent, and the spending ledger, in that order.
    let permit = c
        .gate
        .try_acquire_owned(&scoped.id)
        .map_err(|error| match error {
            GateError::Busy { max: 0, .. } => "The model provider is paused.".to_string(),
            GateError::Busy { .. } => "The model provider is busy.".to_string(),
            GateError::UnknownProvider(_) | GateError::Persist(_) => {
                "The provider concurrency limit could not be checked.".to_string()
            }
        })?;
    let request = ModelOnlyTurn::new(restricted, &scoped, None)
        .map_err(|_| "The scoped model connection could not be prepared.".to_string())?;
    let session = format!("experiment-hosted:{task}:{}", uuid::Uuid::new_v4());
    let spend = RunSpend {
        controller: c,
        project,
        card: Some(card),
        session: &session,
        attempt: &session,
        agent: "experiment-agent",
        call_budget: None,
        details: UsageDetails {
            project_id: Some(project.to_string()),
            card_id: Some(card.to_string()),
            kind: UsageKind::Card,
            ..Default::default()
        },
    };
    let request_id = spend.begin(&scoped).map_err(|error| match error {
        AgentError::SpendingPaused(_) => "A spending limit prevents the scoped turn.".to_string(),
        _ => "The scoped turn could not be admitted.".to_string(),
    })?;

    let reply = match request.run(
        &scoped,
        secret,
        system,
        data,
        &c.gate,
        &c.queue,
        permit,
        |_| allowed(),
        || spend.finish_without_charge(&request_id),
        || spend.resume_unsent_request(&request_id),
    ) {
        Ok(reply) => reply,
        // Known unsent: the connector proved no request left this host, the
        // provider refused before inference, or the turn lost its conditions.
        // The intent is settled at zero; nothing was charged.
        Err(ModelOnlyRequestError::NotSent) => {
            return Err("The scoped model could not be reached.".into());
        }
        Err(ModelOnlyRequestError::RetryDenied) => {
            return Err("The scoped turn no longer meets its conditions.".into());
        }
        Err(ModelOnlyRequestError::SpendingPaused) => {
            return Err("A spending limit prevents the scoped model retry.".into());
        }
        Err(ModelOnlyRequestError::Rejected(_)) => {
            return Err("The provider rejected the request before inference.".into());
        }
        // A measured partial reply is charged like any completed request.
        Err(ModelOnlyRequestError::Uncertain(_, Some(sample))) => {
            let _ = spend.finish(
                &request_id,
                &sample,
                InferenceMeasurements {
                    requests: 1,
                    errors: 1,
                    ..Default::default()
                },
            );
            return Err(
                "unknown: The scoped model request may have run; it was not retried.".into(),
            );
        }
        // Everything else, including accounting ambiguity, may have run:
        // never replay it. Leave the intent unsettled and let the parent
        // retain the reservation and fence.
        Err(_) => {
            return Err(
                "unknown: The scoped model request may have run; it was not retried.".into(),
            );
        }
    };

    // The completed request is charged before its text is judged. A failure
    // here is post-send: the parent keeps the reservation and fences.
    spend
        .finish(&request_id, &reply.sample, reply.metrics)
        .map_err(|_| "unknown: The scoped model usage could not be recorded.".to_string())?;
    if reply.truncated {
        return Err("unknown: The scoped model reached its output limit.".into());
    }
    let Some(text) = reply.text else {
        return Err("unknown: The scoped model returned no text reply.".into());
    };
    if secret.is_some_and(|value| text.contains(value)) {
        return Err("unknown: The scoped model reply disclosed the credential.".into());
    }

    // The settled ledger row is the honest charge. A provider-supplied cost
    // is definitive: charge it exactly, overage and all. Without one the
    // provider may have omitted part of its usage — a successful reply can
    // report only prompt_tokens — so the token counts are a lower bound,
    // not a measurement: charge at least the reserved worst case and keep
    // any measured overage.
    let rows = c
        .usage
        .attempt_records(&session)
        .map_err(|_| "unknown: The scoped model usage could not be recorded.".to_string())?;
    let row = rows
        .into_iter()
        .find(|row| row.usage.id == request_id)
        .ok_or("unknown: The scoped model usage could not be recorded.")?;
    let charged = if let Some(reported) = reply.sample.cost {
        micros(reported).unwrap_or(u64::MAX)
    } else {
        let measured = match crate::stats::spending_cost(&row, &price, Some(&scoped)) {
            Some(cost) => micros(cost).unwrap_or(u64::MAX),
            None => 0,
        };
        worst.max(measured)
    };
    Ok((text, charged))
}

/// Worst-case micros for one model-only turn: the conservative prompt bound
/// plus the full output cap, priced at the highest applicable rates. `None`
/// means the price cannot be used for a budget check.
fn worst_case_micros(prompt_bound: u64, price: Option<&Price>) -> Option<u64> {
    let rates = price?.rates(prompt_bound);
    // Cache tokens are part of the prompt; take the highest input-side rate
    // so a cache-write-heavy prompt can never cost more than the bound.
    let input = rates
        .input
        .max(rates.cache_read.unwrap_or(f64::MIN))
        .max(rates.cache_write.unwrap_or(f64::MIN));
    // A tariff with a separate reasoning rate can bill every output token at
    // that rate; the worst case charges the higher of the two.
    let output = rates.output.max(rates.reasoning.unwrap_or(0.0));
    let usd =
        prompt_bound as f64 / 1_000_000.0 * input + MAX_OUTPUT_TOKENS as f64 / 1_000_000.0 * output;
    micros(usd)
}

/// Micros from a USD amount. Rounds up so a reservation is never under-
/// charged, and absorbs float noise around exact values (the 25.000000000000004
/// that clean token counts and rates produce).
fn micros(usd: f64) -> Option<u64> {
    if !usd.is_finite() || usd < 0.0 {
        return None;
    }
    let scaled = usd * 1_000_000.0;
    let micros = if (scaled - scaled.round()).abs() <= 1e-6 {
        scaled.round()
    } else {
        scaled.ceil()
    };
    if micros > u64::MAX as f64 {
        None
    } else {
        Some(micros as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::turn;
    use crate::controller::Controller;
    use crate::pricing::{Price, PriceOverride, Rates};
    use crate::provider_config::{
        AuthSource, ProviderConfig, ProviderKind, ProviderProtocol, ProviderRequestSettings,
    };
    use crate::sandbox::ProjectSettings;
    use serde_json::{json, Value};
    use std::collections::BTreeMap;
    use std::time::Duration;
    use tiny_http::{Response, Server};

    const SYSTEM: &str = "You are a fixture for one scoped turn.";
    const DATA: &str = r#"{"task":"one turn"}"#;
    const SECRET: &str = "fixture-secret-sentinel-value";
    // The fixture price is USD per million tokens: $1 in, $2 out.
    const INPUT_RATE: f64 = 1.0;
    const OUTPUT_RATE: f64 = 2.0;
    const PROMPT_TOKENS: u64 = 11;
    const OUTPUT_TOKENS: u64 = 7;

    fn fixture(name: &str) -> (Controller, String, String) {
        let c = Controller::open_fixture(&Controller::scratch(name), 1).unwrap();
        let project = c.board.create_project("experiment host").unwrap().id;
        let card = c
            .board
            .create_card(&project, "Hosted turn", "card body", 0, &[])
            .unwrap()
            .id;
        (c, project, card)
    }

    fn provider(
        c: &Controller,
        kind: ProviderKind,
        protocol: ProviderProtocol,
        endpoint: &str,
    ) -> ProviderConfig {
        c.providers
            .create_with_protocol(
                "hosted turn fixture",
                kind,
                "fixture-model",
                Some(endpoint),
                AuthSource::None,
                protocol,
            )
            .unwrap()
    }

    fn price(c: &Controller, provider: &ProviderConfig) {
        c.pricing
            .set_override(&PriceOverride {
                provider_id: provider.id.clone(),
                model_id: provider.model.clone(),
                rates: Rates {
                    input: INPUT_RATE,
                    output: OUTPUT_RATE,
                    ..Default::default()
                },
                free: false,
            })
            .unwrap();
    }

    /// A provider carrying the operator's request settings: custom headers
    /// and the TLS verification opt-in.
    fn provider_with(
        c: &Controller,
        kind: ProviderKind,
        protocol: ProviderProtocol,
        endpoint: &str,
        auth: AuthSource,
        headers: BTreeMap<String, String>,
        tls_skip_verify: bool,
    ) -> ProviderConfig {
        c.providers
            .create_with_request_settings(
                "hosted turn fixture",
                kind,
                "fixture-model",
                Some(endpoint),
                auth,
                protocol,
                ProviderRequestSettings {
                    headers,
                    tls_skip_verify,
                    ..Default::default()
                },
            )
            .unwrap()
    }

    /// The conservative preflight worst case for the fixture system and data
    /// at the fixture rates, computed with the module's own bound.
    fn worst_case_for(system: &str, data: &str) -> u64 {
        let bound = system.len() + data.len() + super::FRAMING_TOKENS;
        let price: Price = serde_json::from_value(json!({
            "input": INPUT_RATE,
            "output": OUTPUT_RATE,
        }))
        .unwrap();
        super::worst_case_micros(bound as u64, Some(&price)).unwrap()
    }

    fn openai_reply(text: &str, finish: &str) -> Response<std::io::Cursor<Vec<u8>>> {
        Response::from_string(
            json!({
                "choices": [{"message": {"content": text}, "finish_reason": finish}],
                "usage": {"prompt_tokens": PROMPT_TOKENS, "completion_tokens": OUTPUT_TOKENS}
            })
            .to_string(),
        )
    }

    fn anthropic_reply(text: &str) -> Response<std::io::Cursor<Vec<u8>>> {
        Response::from_string(
            json!({
                "content": [{"type": "text", "text": text}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": PROMPT_TOKENS, "output_tokens": OUTPUT_TOKENS}
            })
            .to_string(),
        )
    }

    /// Answers exactly one request and returns the path, JSON body, and
    /// request headers seen. Header names are lowercased for comparison.
    fn serve_recording(
        server: &Server,
        reply: Response<std::io::Cursor<Vec<u8>>>,
    ) -> (String, Value, Vec<(String, String)>) {
        let mut request = server
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .expect("the turn sends one request");
        let path = request.url().to_owned();
        assert_eq!(request.method(), &tiny_http::Method::Post);
        let headers = request
            .headers()
            .iter()
            .map(|header| {
                let name: &str = header.field.as_str().as_ref();
                let value: &str = header.value.as_ref();
                (name.to_lowercase(), value.to_owned())
            })
            .collect();
        let body = serde_json::from_reader(request.as_reader()).unwrap();
        let _ = request.respond(reply);
        (path, body, headers)
    }

    /// Answers exactly one request and returns the path and JSON body seen.
    fn serve(server: &Server, reply: Response<std::io::Cursor<Vec<u8>>>) -> (String, Value) {
        let (path, body, _) = serve_recording(server, reply);
        (path, body)
    }

    fn records(c: &Controller) -> usize {
        c.usage.summary_all().unwrap().records
    }

    #[test]
    fn hosted_openai_turn_returns_one_text_reply_and_charges_priced_tokens() {
        let (c, project, card) = fixture("hosted-openai-turn");
        let server = Server::http("127.0.0.1:0").unwrap();
        let p = provider(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            &format!("http://{}/v1", server.server_addr()),
        );
        price(&c, &p);
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| serve(&server, openai_reply("the answer", "stop")));
            let (text, micros) = turn(
                &c,
                &project,
                &card,
                "task-one",
                &p,
                None,
                SYSTEM,
                DATA.into(),
                30,
                1_000_000,
                &|| true,
            )
            .unwrap();
            let (path, body) = worker.join().unwrap();
            assert_eq!(path, "/v1/chat/completions");
            assert_eq!(body["model"], "fixture-model");
            assert_eq!(body["max_tokens"], json!(2048));
            assert!(body.get("tools").is_none() && body.get("functions").is_none());
            let messages = body["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[0]["role"], "system");
            assert_eq!(messages[0]["content"], SYSTEM);
            assert_eq!(messages[1]["role"], "user");
            assert_eq!(messages[1]["content"], DATA);
            assert_eq!(text, "the answer");
            // The provider supplied no definitive cost: the charge is the
            // conservative worst case, not the reported token count.
            assert_eq!(micros, worst_case_for(SYSTEM, DATA));
            assert!(server.try_recv().unwrap().is_none());
        });
        let rows = c
            .usage
            .stats_records(
                Some(&project),
                Some(&p.id),
                None,
                None,
                None,
                None,
                chrono::Utc::now(),
                false,
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].details.card_id.as_deref(), Some(card.as_str()));
        assert_eq!(rows[0].usage.sample.input_tokens, PROMPT_TOKENS);
        assert_eq!(rows[0].usage.sample.output_tokens, OUTPUT_TOKENS);
    }

    #[test]
    fn hosted_anthropic_turn_returns_one_text_reply_and_charges_priced_tokens() {
        let (c, project, card) = fixture("hosted-anthropic-turn");
        let server = Server::http("127.0.0.1:0").unwrap();
        let p = provider(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::Anthropic,
            &format!("http://{}", server.server_addr()),
        );
        price(&c, &p);
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| serve(&server, anthropic_reply("the answer")));
            let (text, micros) = turn(
                &c,
                &project,
                &card,
                "task-one",
                &p,
                None,
                SYSTEM,
                DATA.into(),
                30,
                1_000_000,
                &|| true,
            )
            .unwrap();
            let (path, body) = worker.join().unwrap();
            assert_eq!(path, "/v1/messages");
            assert_eq!(body["model"], "fixture-model");
            assert_eq!(body["max_tokens"], json!(2048));
            assert!(body.get("tools").is_none());
            assert_eq!(body["system"], SYSTEM);
            let messages = body["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0]["role"], "user");
            assert_eq!(messages[0]["content"][0]["text"], DATA);
            assert_eq!(text, "the answer");
            // The provider supplied no definitive cost: the charge is the
            // conservative worst case, not the reported token count.
            assert_eq!(micros, worst_case_for(SYSTEM, DATA));
            assert!(server.try_recv().unwrap().is_none());
        });
        assert_eq!(records(&c), 1);
    }

    #[test]
    fn dense_input_cannot_borrow_from_the_next_turn() {
        let (c, project, card) = fixture("hosted-byte-bound");
        let server = Server::http("127.0.0.1:0").unwrap();
        let p = provider(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            &format!("http://{}/v1", server.server_addr()),
        );
        price(&c, &p);
        let result = turn(
            &c,
            &project,
            &card,
            "task-one",
            &p,
            None,
            SYSTEM,
            " a".repeat(3000),
            1,
            9000,
            &|| true,
        );
        assert!(server.try_recv().unwrap().is_none());
        assert!(result.unwrap_err().contains("remaining model budget"));
    }

    #[test]
    fn budget_denial_sends_no_request_and_records_no_usage() {
        let (c, project, card) = fixture("hosted-budget-denial");
        let server = Server::http("127.0.0.1:0").unwrap();
        let p = provider(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            &format!("http://{}/v1", server.server_addr()),
        );
        price(&c, &p);
        // The worst case covers 2048 output tokens; 100 micros cannot.
        let error = turn(
            &c,
            &project,
            &card,
            "task-one",
            &p,
            None,
            SYSTEM,
            DATA.into(),
            30,
            100,
            &|| true,
        )
        .unwrap_err();
        assert_eq!(
            error,
            "The remaining model budget cannot cover the worst case for this turn."
        );
        assert!(!error.starts_with("unknown:"));
        assert!(server.try_recv().unwrap().is_none());
        assert_eq!(records(&c), 0);
    }

    #[test]
    fn hosted_model_without_a_price_is_rejected() {
        let (c, project, card) = fixture("hosted-unpriced");
        let server = Server::http("127.0.0.1:0").unwrap();
        let p = provider(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            &format!("http://{}/v1", server.server_addr()),
        );
        let error = turn(
            &c,
            &project,
            &card,
            "task-one",
            &p,
            None,
            SYSTEM,
            DATA.into(),
            30,
            1_000_000,
            &|| true,
        )
        .unwrap_err();
        assert_eq!(
            error,
            "The hosted model has no price. Add a price override before running the turn."
        );
        assert!(!error.starts_with("unknown:"));
        assert!(server.try_recv().unwrap().is_none());
        assert_eq!(records(&c), 0);
    }

    #[test]
    fn local_runs_free_only_when_an_override_marks_it_free() {
        let (c, project, card) = fixture("local-free-turn");
        let server = Server::http("127.0.0.1:0").unwrap();
        let p = provider(
            &c,
            ProviderKind::Local,
            ProviderProtocol::OpenAI,
            &format!("http://{}/v1", server.server_addr()),
        );
        // An unpriced local model is never silently free: the turn is
        // refused before any effect.
        let error = turn(
            &c,
            &project,
            &card,
            "task-one",
            &p,
            None,
            SYSTEM,
            DATA.into(),
            30,
            0,
            &|| true,
        )
        .unwrap_err();
        assert!(error.contains("no price"), "{error}");
        assert!(!error.starts_with("unknown:"), "{error}");
        assert!(server.try_recv().unwrap().is_none());
        assert_eq!(records(&c), 0);
        // An explicit free override makes local inference free: even a zero
        // reservation runs, and the turn charges nothing.
        c.pricing
            .set_override(&PriceOverride {
                provider_id: p.id.clone(),
                model_id: p.model.clone(),
                rates: Rates {
                    input: 0.0,
                    output: 0.0,
                    ..Default::default()
                },
                free: true,
            })
            .unwrap();
        let (text, micros) = std::thread::scope(|scope| {
            let worker = scope.spawn(|| serve(&server, openai_reply("the answer", "stop")));
            let result = turn(
                &c,
                &project,
                &card,
                "task-two",
                &p,
                None,
                SYSTEM,
                DATA.into(),
                30,
                0,
                &|| true,
            )
            .unwrap();
            let _ = worker.join().unwrap();
            result
        });
        assert_eq!(text, "the answer");
        assert_eq!(micros, 0);
        // A priced override prices the same target like any model.
        price(&c, &p);
        let (text, micros) = std::thread::scope(|scope| {
            let worker = scope.spawn(|| serve(&server, openai_reply("the answer", "stop")));
            let result = turn(
                &c,
                &project,
                &card,
                "task-three",
                &p,
                None,
                SYSTEM,
                DATA.into(),
                30,
                1_000_000,
                &|| true,
            )
            .unwrap();
            let _ = worker.join().unwrap();
            result
        });
        assert_eq!(text, "the answer");
        assert_eq!(micros, worst_case_for(SYSTEM, DATA));
        assert_eq!(records(&c), 2);
    }

    #[test]
    fn project_policy_denies_hosted_turns_when_local_only() {
        let (c, project, card) = fixture("hosted-local-only");
        let server = Server::http("127.0.0.1:0").unwrap();
        let p = provider(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            &format!("http://{}/v1", server.server_addr()),
        );
        c.board
            .set_project_settings(
                &project,
                &ProjectSettings {
                    local_only: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let error = turn(
            &c,
            &project,
            &card,
            "task-one",
            &p,
            None,
            SYSTEM,
            DATA.into(),
            30,
            1_000_000,
            &|| true,
        )
        .unwrap_err();
        assert_eq!(
            error,
            "The project policy does not allow hosted model inference."
        );
        assert!(!error.starts_with("unknown:"));
        assert!(server.try_recv().unwrap().is_none());
        assert_eq!(records(&c), 0);
    }

    #[test]
    fn task_that_no_longer_allows_turns_is_denied_before_any_effect() {
        let (c, project, card) = fixture("hosted-not-allowed");
        let server = Server::http("127.0.0.1:0").unwrap();
        let p = provider(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            &format!("http://{}/v1", server.server_addr()),
        );
        price(&c, &p);
        let error = turn(
            &c,
            &project,
            &card,
            "task-one",
            &p,
            None,
            SYSTEM,
            DATA.into(),
            30,
            1_000_000,
            &|| false,
        )
        .unwrap_err();
        assert_eq!(error, "The scoped turn no longer meets its conditions.");
        assert!(!error.starts_with("unknown:"));
        assert!(server.try_recv().unwrap().is_none());
        assert_eq!(records(&c), 0);
    }

    #[test]
    fn refused_connection_is_known_unsent_and_settled_at_zero() {
        let (c, project, card) = fixture("hosted-refused");
        let (_socket, endpoint) = crate::chat_tools::provider_recovery_tests::paused_listener();
        let p = provider(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            &endpoint,
        );
        price(&c, &p);
        let error = turn(
            &c,
            &project,
            &card,
            "task-one",
            &p,
            None,
            SYSTEM,
            DATA.into(),
            30,
            1_000_000,
            &|| true,
        )
        .unwrap_err();
        // The connector proved no send: known unsent, no fence needed.
        assert_eq!(error, "The scoped model could not be reached.");
        assert!(!error.starts_with("unknown:"));
        let usage = c.usage.summary_all().unwrap();
        assert_eq!(usage.records, 1);
        assert_eq!(usage.cost, Some(0.0));
    }

    #[test]
    fn post_send_failure_is_fenced_as_unknown_without_a_raw_body() {
        let (c, project, card) = fixture("hosted-post-send");
        let server = Server::http("127.0.0.1:0").unwrap();
        let p = provider(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            &format!("http://{}/v1", server.server_addr()),
        );
        price(&c, &p);
        let error = std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                serve(
                    &server,
                    Response::from_string(format!("private 503 body {SECRET}"))
                        .with_status_code(503),
                )
            });
            let result = turn(
                &c,
                &project,
                &card,
                "task-one",
                &p,
                None,
                SYSTEM,
                DATA.into(),
                30,
                1_000_000,
                &|| true,
            );
            let _ = worker.join().unwrap();
            result
        })
        .unwrap_err();
        // A 503 may have run server-side: the parent must fence and retain.
        assert!(error.starts_with("unknown:"), "{error}");
        assert!(!error.contains("private 503 body"), "{error}");
        assert!(!error.contains(SECRET), "{error}");
        assert_eq!(records(&c), 1);
    }

    #[test]
    fn credential_echoed_by_the_model_is_fenced_after_settling() {
        let (c, project, card) = fixture("hosted-credential-echo");
        let server = Server::http("127.0.0.1:0").unwrap();
        let p = provider(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            &format!("http://{}/v1", server.server_addr()),
        );
        price(&c, &p);
        let leaked = format!("the answer leaks {SECRET}");
        let error = std::thread::scope(|scope| {
            let worker = scope.spawn(|| serve(&server, openai_reply(&leaked, "stop")));
            let result = turn(
                &c,
                &project,
                &card,
                "task-one",
                &p,
                Some(SECRET),
                SYSTEM,
                DATA.into(),
                30,
                1_000_000,
                &|| true,
            );
            let _ = worker.join().unwrap();
            result
        })
        .unwrap_err();
        assert_eq!(
            error,
            "unknown: The scoped model reply disclosed the credential."
        );
        assert!(!error.contains(SECRET));
        // The completed request is still charged honestly in the ledger.
        assert_eq!(records(&c), 1);
    }

    #[test]
    fn truncated_reply_is_fenced_after_settling() {
        let (c, project, card) = fixture("hosted-truncated");
        let server = Server::http("127.0.0.1:0").unwrap();
        let p = provider(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            &format!("http://{}/v1", server.server_addr()),
        );
        price(&c, &p);
        let error = std::thread::scope(|scope| {
            let worker = scope.spawn(|| serve(&server, openai_reply("partial", "length")));
            let result = turn(
                &c,
                &project,
                &card,
                "task-one",
                &p,
                None,
                SYSTEM,
                DATA.into(),
                30,
                1_000_000,
                &|| true,
            );
            let _ = worker.join().unwrap();
            result
        })
        .unwrap_err();
        assert_eq!(error, "unknown: The scoped model reached its output limit.");
        assert_eq!(records(&c), 1);
    }

    #[test]
    fn a_scoped_turn_sends_no_inherited_provider_headers() {
        // Credential scope none: the provider needs no sign-in, but its
        // custom headers can carry the operator's own auth (x-api-key,
        // Cookie) and must never ride along with the scoped request.
        let (c, project, card) = fixture("hosted-header-scope-none");
        let server = Server::http("127.0.0.1:0").unwrap();
        let mut headers = BTreeMap::new();
        headers.insert("x-api-key".into(), "inherited-provider-key".into());
        headers.insert("Cookie".into(), "session=inherited".into());
        let p = provider_with(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            &format!("http://{}/v1", server.server_addr()),
            AuthSource::None,
            headers,
            false,
        );
        price(&c, &p);
        let outcome = std::thread::scope(|scope| {
            let worker =
                scope.spawn(|| serve_recording(&server, openai_reply("the answer", "stop")));
            let result = turn(
                &c,
                &project,
                &card,
                "task-one",
                &p,
                None,
                SYSTEM,
                DATA.into(),
                30,
                1_000_000,
                &|| true,
            );
            let seen = worker.join().unwrap();
            (result, seen)
        });
        let (text, _charged) = outcome
            .0
            .expect("the scoped turn succeeds without the inherited headers");
        let (path, body, sent) = outcome.1;
        assert_eq!(path, "/v1/chat/completions");
        assert_eq!(body["model"], "fixture-model");
        assert_eq!(text, "the answer");
        assert!(
            !sent.iter().any(|(name, _)| name == "x-api-key"),
            "the inherited x-api-key header was sent: {sent:?}"
        );
        assert!(
            !sent.iter().any(|(name, _)| name == "cookie"),
            "the inherited Cookie header was sent: {sent:?}"
        );
        assert!(server.try_recv().unwrap().is_none());
    }

    #[test]
    fn a_scoped_credential_replaces_inherited_auth_headers() {
        // With a scoped credential the protocol layer authenticates the
        // request itself: the operator's inherited x-api-key header must be
        // dropped so no second, unscoped auth rides along.
        let (c, project, card) = fixture("hosted-header-auth");
        let server = Server::http("127.0.0.1:0").unwrap();
        let mut headers = BTreeMap::new();
        headers.insert("x-api-key".into(), "inherited-provider-key".into());
        let p = provider_with(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            &format!("http://{}/v1", server.server_addr()),
            AuthSource::Env {
                var: "ENTROPY_SCOPED_CREDENTIAL_UNUSED".into(),
            },
            headers,
            false,
        );
        price(&c, &p);
        let outcome = std::thread::scope(|scope| {
            let worker =
                scope.spawn(|| serve_recording(&server, openai_reply("the answer", "stop")));
            let result = turn(
                &c,
                &project,
                &card,
                "task-one",
                &p,
                Some(SECRET),
                SYSTEM,
                DATA.into(),
                30,
                1_000_000,
                &|| true,
            );
            let seen = worker.join().unwrap();
            (result, seen)
        });
        let (text, _charged) = outcome
            .0
            .expect("the scoped credential authenticates the turn");
        let (_path, _body, sent) = outcome.1;
        assert_eq!(text, "the answer");
        let auth = sent
            .iter()
            .find(|(name, _)| name == "authorization")
            .map(|(_, value)| value.clone());
        assert_eq!(
            auth.as_deref(),
            Some(format!("Bearer {SECRET}").as_str()),
            "the scoped credential did not authenticate: {sent:?}"
        );
        assert!(
            !sent.iter().any(|(name, _)| name == "x-api-key"),
            "the inherited x-api-key header was sent: {sent:?}"
        );
        assert!(server.try_recv().unwrap().is_none());
    }

    #[test]
    fn an_insecure_tls_bypass_is_refused_before_any_effect() {
        // A local provider asking for skipped TLS verification (a self-signed
        // LAN server) must not drag the scoped turn into unverified trust.
        let (c, project, card) = fixture("hosted-tls-bypass");
        let (_socket, endpoint) = crate::chat_tools::provider_recovery_tests::paused_listener();
        let p = provider_with(
            &c,
            ProviderKind::Local,
            ProviderProtocol::OpenAI,
            &endpoint,
            AuthSource::None,
            BTreeMap::new(),
            true,
        );
        price(&c, &p);
        let error = turn(
            &c,
            &project,
            &card,
            "task-one",
            &p,
            None,
            SYSTEM,
            DATA.into(),
            30,
            1_000_000,
            &|| true,
        )
        .unwrap_err();
        // Refused before any effect: known unsent, no fence, nothing sent,
        // nothing recorded.
        assert!(error.contains("TLS"), "{error}");
        assert!(!error.starts_with("unknown:"), "{error}");
        assert_eq!(records(&c), 0);
    }

    #[test]
    fn partial_provider_usage_charges_at_least_the_worst_case() {
        let (c, project, card) = fixture("hosted-partial-usage");
        let server = Server::http("127.0.0.1:0").unwrap();
        let p = provider(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            &format!("http://{}/v1", server.server_addr()),
        );
        price(&c, &p);
        // A successful reply whose usage reports only the prompt count: the
        // completion count is unknown, so the token cost is a lower bound,
        // not a measurement.
        let reply = Response::from_string(
            json!({
                "choices": [{"message": {"content": "the answer"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": PROMPT_TOKENS}
            })
            .to_string(),
        );
        let (text, charged) = std::thread::scope(|scope| {
            let worker = scope.spawn(|| serve(&server, reply));
            let result = turn(
                &c,
                &project,
                &card,
                "task-one",
                &p,
                None,
                SYSTEM,
                DATA.into(),
                30,
                1_000_000,
                &|| true,
            );
            let _ = worker.join().unwrap();
            result.unwrap()
        });
        assert_eq!(text, "the answer");
        // Charged at least the conservative preflight worst case.
        assert!(
            charged >= worst_case_for(SYSTEM, DATA),
            "partial usage undercharged: {charged}"
        );
        assert_eq!(records(&c), 1);
    }

    #[test]
    fn a_provider_reported_cost_is_charged_exactly() {
        let (c, project, card) = fixture("hosted-reported-cost");
        let server = Server::http("127.0.0.1:0").unwrap();
        let p = provider(
            &c,
            ProviderKind::Hosted,
            ProviderProtocol::OpenAI,
            &format!("http://{}/v1", server.server_addr()),
        );
        price(&c, &p);
        // A definitive provider cost is charged as given, even above the
        // worst case: the measured overage is preserved.
        let overage = Response::from_string(
            json!({
                "choices": [{"message": {"content": "the answer"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": PROMPT_TOKENS, "completion_tokens": OUTPUT_TOKENS,
                          "cost": 0.01}
            })
            .to_string(),
        );
        let (text, charged) = std::thread::scope(|scope| {
            let worker = scope.spawn(|| serve(&server, overage));
            let result = turn(
                &c,
                &project,
                &card,
                "task-one",
                &p,
                None,
                SYSTEM,
                DATA.into(),
                30,
                1_000_000,
                &|| true,
            );
            let _ = worker.join().unwrap();
            result.unwrap()
        });
        assert_eq!(text, "the answer");
        assert_eq!(charged, 10_000, "the reported overage was not preserved");
        // A definitive cost also lifts the worst-case floor off a partial
        // usage report.
        let partial = Response::from_string(
            json!({
                "choices": [{"message": {"content": "the answer"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": PROMPT_TOKENS, "cost": 0.000002}
            })
            .to_string(),
        );
        let (text, charged) = std::thread::scope(|scope| {
            let worker = scope.spawn(|| serve(&server, partial));
            let result = turn(
                &c,
                &project,
                &card,
                "task-two",
                &p,
                None,
                SYSTEM,
                DATA.into(),
                30,
                1_000_000,
                &|| true,
            );
            let _ = worker.join().unwrap();
            result.unwrap()
        });
        assert_eq!(text, "the answer");
        assert_eq!(charged, 2, "the definitive cost was not charged exactly");
        assert_eq!(records(&c), 2);
    }
}
