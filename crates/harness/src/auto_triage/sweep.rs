//! Admit automatic triage independently of work that is already ready to run.

use super::inference::{self, PlanError};
use crate::{
    board::{auto_triage::Failure, CardStatus},
    controller::Controller,
};

impl Controller {
    pub(crate) fn sweep_auto_triage(&self) -> Result<(), String> {
        if self.on_phone() && !self.phone_runs.accepts() {
            return Ok(());
        }
        for project in self.board.projects().map_err(|err| err.to_string())? {
            self.board
                .settle_auto_triage_trackers(&project.id)
                .map_err(|err| err.to_string())?;
            if !self
                .board
                .project_settings(&project.id)
                .map_err(|err| err.to_string())?
                .auto_triage_enabled()
            {
                continue;
            }
            for card in self
                .board
                .cards(&project.id)
                .map_err(|err| err.to_string())?
                .into_iter()
                .filter(|card| card.status == CardStatus::Triage)
            {
                let Some(claim) = self
                    .board
                    .claim_auto_triage(&card)
                    .map_err(|err| err.to_string())?
                else {
                    continue;
                };
                let failure = match inference::plan(self, &claim) {
                    Ok(decision) => {
                        self.board
                            .apply_auto_triage(&claim, &decision)
                            .map_err(|err| err.to_string())?;
                        return Ok(());
                    }
                    Err(PlanError::Busy) => {
                        // The adapter has not sent a request. No other outcome
                        // can release this durable claim for another attempt.
                        self.board
                            .defer_auto_triage(&claim)
                            .map_err(|err| err.to_string())?;
                        break;
                    }
                    Err(PlanError::Denied(reason)) => Failure::Denied(reason),
                    Err(PlanError::Unavailable(reason)) => Failure::Unavailable(reason),
                    Err(PlanError::InvalidDecision(reason)) => Failure::InvalidDecision(reason),
                    Err(PlanError::Uncertain) => Failure::Interrupted,
                };
                self.board
                    .fail_auto_triage(&claim, failure)
                    .map_err(|err| err.to_string())?;
                // Do not turn a burst of new cards into an inference burst.
                return Ok(());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model_routing::{ModelRoute, ModelTarget},
        provider_config::{AuthSource, ProviderKind},
        sandbox::ProjectSettings,
    };
    use serde_json::json;
    use std::time::Duration;
    use tiny_http::{Response, Server};

    #[test]
    fn busy_provider_does_not_hold_up_another_project() {
        let c = Controller::open_fixture(&Controller::scratch("auto-triage-busy"), 1).unwrap();
        c.board.create_project("First").unwrap();
        c.board.create_project("Second").unwrap();
        let projects = c
            .board
            .projects()
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect::<Vec<_>>();
        assert_eq!(projects.len(), 2);
        let mut cards = Vec::new();
        let mut providers = Vec::new();
        let servers = [
            Server::http("127.0.0.1:0").unwrap(),
            Server::http("127.0.0.1:0").unwrap(),
        ];
        for (project, server) in projects.iter().zip(&servers) {
            c.board
                .set_project_settings(
                    project,
                    &ProjectSettings {
                        auto_triage: true,
                        ..Default::default()
                    },
                )
                .unwrap();
            cards.push(
                c.board
                    .create_triage_card(project, "Show total", "Show the count", 0)
                    .unwrap(),
            );
            let p = c
                .providers
                .create(
                    &format!("Triage fixture {project}"),
                    ProviderKind::Local,
                    "fixture",
                    Some(&format!("http://{}/v1", server.server_addr())),
                    AuthSource::None,
                )
                .unwrap();
            c.routes
                .upsert(&ModelRoute {
                    key: project.clone(),
                    project_id: Some(project.clone()),
                    primary: ModelTarget {
                        provider_id: p.id.clone(),
                        model: "fixture".into(),
                    },
                    fallbacks: vec![],
                })
                .unwrap();
            providers.push(p.id);
        }
        c.gate.set_limit(&providers[0], Some(1)).unwrap();
        let _busy = c.gate.try_acquire(&providers[0]).unwrap();

        std::thread::scope(|scope| {
            let mock = scope.spawn(|| {
                if let Some(request) = servers[1].recv_timeout(Duration::from_secs(3)).unwrap() {
                    let plan = json!({"kind": "single", "specification": {
                        "goal": "Show total", "approach": "Sum rows", "acceptance_checks": ["Show zero when empty"]
                    }});
                    request.respond(Response::from_string(json!({
                        "choices": [{"message": {"content": plan.to_string()}, "finish_reason": "stop"}]
                    }).to_string())).unwrap();
                    true
                } else {
                    false
                }
            });
            c.sweep_auto_triage().unwrap();
            assert!(
                mock.join().unwrap(),
                "another project's idle model should receive the request"
            );
        });
        assert!(servers[0].try_recv().unwrap().is_none());
        assert_eq!(
            c.board.card(&cards[0].id).unwrap().status,
            CardStatus::Triage
        );
        assert_eq!(c.board.card(&cards[1].id).unwrap().status, CardStatus::Todo);
    }

    #[test]
    fn enabling_dispatch_triages_existing_idea_once_and_leaves_manual_project_alone() {
        let controller =
            Controller::open_fixture(&Controller::scratch("auto-triage-sweep"), 1).unwrap();
        let enabled = controller.board.create_project("Automatic").unwrap();
        let manual = controller.board.create_project("Manual").unwrap();
        controller
            .board
            .set_project_settings(
                &manual.id,
                &ProjectSettings {
                    auto_triage: false,
                    auto_dispatch: false,
                    ..Default::default()
                },
            )
            .unwrap();
        let mut settings = controller.board.project_settings(&manual.id).unwrap();
        controller
            .board
            .set_project_settings(&enabled.id, &settings)
            .unwrap();
        let source = controller
            .board
            .create_triage_card(&enabled.id, "Show a total", "Show totals for each page", 0)
            .unwrap();
        let untouched = controller
            .board
            .create_triage_card(&manual.id, "Manual intake", "Leave in triage", 0)
            .unwrap();
        controller.sweep_auto_triage().unwrap();
        assert_eq!(
            controller.board.card(&source.id).unwrap().status,
            CardStatus::Triage
        );
        settings.auto_dispatch = true;
        controller
            .board
            .set_project_settings(&enabled.id, &settings)
            .unwrap();
        let server = Server::http("127.0.0.1:0").unwrap();
        let provider = controller
            .providers
            .create(
                "Triage fixture",
                ProviderKind::Local,
                "triage-fixture",
                Some(&format!("http://{}/v1", server.server_addr())),
                AuthSource::None,
            )
            .unwrap();
        controller
            .routes
            .upsert(&ModelRoute {
                key: "orchestrator".into(),
                project_id: None,
                primary: ModelTarget {
                    provider_id: provider.id,
                    model: "triage-fixture".into(),
                },
                fallbacks: vec![],
            })
            .unwrap();

        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let request = server
                    .recv_timeout(Duration::from_secs(4))
                    .unwrap()
                    .expect("enabling dispatch must schedule the pending idea");
                let text = json!({
                    "kind": "single",
                    "specification": {
                        "goal": "Show a total per page",
                        "approach": "Sum the visible rows",
                        "acceptance_checks": ["An empty page shows zero"]
                    }
                });
                let body = json!({
                    "choices": [{"message": {"content": text.to_string()}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 21, "completion_tokens": 17}
                });
                request.respond(Response::from_string(body.to_string())).unwrap();
            });
            controller.sweep_auto_triage().unwrap();
            worker.join().unwrap();
        });

        let specified = controller.board.card(&source.id).unwrap();
        assert_eq!(specified.status, CardStatus::Todo);
        assert_eq!(specified.body, source.body);
        assert_eq!(
            controller.board.card(&untouched.id).unwrap().status,
            CardStatus::Triage
        );
        assert!(controller.board.attempts(&source.id).unwrap().is_empty());
        assert!(controller
            .board
            .events(&untouched.id)
            .unwrap()
            .iter()
            .all(|event| !event.kind.starts_with("auto_triage.")));
        controller.sweep_auto_triage().unwrap();
        assert!(server.try_recv().unwrap().is_none());
    }
}
