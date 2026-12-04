use super::*;
use crate::hosts;

impl Api {
    pub(super) fn handle_hosts(
        &self,
        operation: Option<crate::server::routes::Hosts>,
        body: &str,
        rest: &[&str],
    ) -> (u16, String) {
        use crate::server::routes::Hosts::*;
        let c = &self.controller;
        let result = match operation {
            Some(GetHosts) => hosts::list(c),
            Some(GetHostsKeys) => hosts::keys(c),
            Some(GetHostsId) => {
                let id = &rest[0];
                hosts::get(c, id)
            }
            Some(PostHosts) => {
                return respond(
                    input(body).and_then(|request| hosts::create(c, request)),
                    201,
                )
            }
            Some(PostHostsIdScanKey) => {
                let id = &rest[0];
                hosts::scan(c, id)
            }
            Some(PostHostsIdConfirmKey) => {
                let id = &rest[0];
                input::<ConfirmKey>(body)
                    .and_then(|request| hosts::confirm(c, id, &request.fingerprint))
            }
            Some(PostHostsIdProbes) => {
                let id = &rest[0];
                return respond(
                    input(body).and_then(|request| hosts::add_probe(c, id, request)),
                    201,
                );
            }
            Some(PostHostsHostProbesProbeRun) => {
                let probe = &rest[2];
                let host = &rest[0];
                hosts::run_probe(c, host, probe)
            }
            Some(GetRunbooksCard) => {
                let card = &rest[0];
                hosts::get_run(c, card)
            }
            Some(PostRunbooksDryRun) => {
                return respond(
                    input(body).and_then(|request| hosts::start_recipe(c, request)),
                    201,
                )
            }
            Some(PostRunbooksCardApprove) => {
                let card = &rest[0];
                input(body).and_then(|request| hosts::approve(c, card, request))
            }
            Some(PostRunbooksCardApply) => {
                let card = &rest[0];
                hosts::apply(c, card)
            }
            Some(PostRunbooksCardRollbackPrepare) => {
                let card = &rest[0];
                hosts::prepare_rollback(c, card)
            }
            Some(PostRunbooksCardRollbackConfirm) => {
                let card = &rest[0];
                input::<ConfirmRollback>(body)
                    .and_then(|request| hosts::rollback(c, card, &request.challenge))
            }
            None => return not_found("Unknown host or runbook route."),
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
