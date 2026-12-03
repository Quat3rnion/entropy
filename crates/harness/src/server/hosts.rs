use super::*;
use crate::hosts;

impl Api {
    pub(super) fn handle_hosts(
        &self,
        method: &str,
        area: &str,
        rest: &[&str],
        body: &str,
    ) -> (u16, String) {
        let c = &self.controller;
        let result = match (method, area, rest) {
            ("GET", "hosts", []) => hosts::list(c),
            ("GET", "hosts", ["keys"]) => hosts::keys(c),
            ("GET", "hosts", [id]) => hosts::get(c, id),
            ("POST", "hosts", []) => {
                return respond(
                    input(body).and_then(|request| hosts::create(c, request)),
                    201,
                )
            }
            ("POST", "hosts", [id, "scan-key"]) => hosts::scan(c, id),
            ("POST", "hosts", [id, "confirm-key"]) => input::<ConfirmKey>(body)
                .and_then(|request| hosts::confirm(c, id, &request.fingerprint)),
            ("POST", "hosts", [id, "probes"]) => {
                return respond(
                    input(body).and_then(|request| hosts::add_probe(c, id, request)),
                    201,
                )
            }
            ("POST", "hosts", [host, "probes", probe, "run"]) => hosts::run_probe(c, host, probe),
            ("GET", "runbooks", [card]) => hosts::get_run(c, card),
            ("POST", "runbooks", ["dry-run"]) => {
                return respond(
                    input(body).and_then(|request| hosts::start_recipe(c, request)),
                    201,
                )
            }
            ("POST", "runbooks", [card, "approve"]) => {
                input(body).and_then(|request| hosts::approve(c, card, request))
            }
            ("POST", "runbooks", [card, "apply"]) => hosts::apply(c, card),
            ("POST", "runbooks", [card, "rollback", "prepare"]) => hosts::prepare_rollback(c, card),
            ("POST", "runbooks", [card, "rollback", "confirm"]) => input::<ConfirmRollback>(body)
                .and_then(|request| hosts::rollback(c, card, &request.challenge)),
            _ => return not_found("Unknown host or runbook route."),
        };
        respond(result, 200)
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmKey {
    fingerprint: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmRollback {
    challenge: String,
}

fn input<T: serde::de::DeserializeOwned>(body: &str) -> Result<T, String> {
    serde_json::from_str(body).map_err(|err| err.to_string())
}

fn respond(result: Result<Value, String>, success: u16) -> (u16, String) {
    result.map_or_else(|err| bad(&err), |value| (success, value.to_string()))
}
