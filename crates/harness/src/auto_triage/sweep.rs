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
            match self.triage_project(&project.id) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(error) => self.report_triage_error(&project.id, &error),
            }
        }
        Ok(())
    }

    /// The key is not the project alone: the dispatch sweep has its own message
    /// for it, and two messages under one key repeat for ever.
    fn report_triage_error(&self, project: &str, error: &str) {
        eprintln!("Automatic triage in project {project} failed: {error}");
        self.notify_project_once(
            &format!("triage:{project}"),
            &format!("Automatic triage in this project failed: {error}"),
        );
    }

    /// Returns true when a request may have been sent, so the pass should end.
    fn triage_project(&self, project_id: &str) -> Result<bool, String> {
        self.board
            .settle_auto_triage_trackers(project_id)
            .map_err(|err| err.to_string())?;
        if !self
            .board
            .project_settings(project_id)
            .map_err(|err| err.to_string())?
            .auto_triage_enabled()
        {
            return Ok(false);
        }
        for card in self
            .board
            .cards(project_id)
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
            let planned = inference::plan(self, &claim);
            let too_large = planned == Err(PlanError::Denied(inference::INPUT_LIMIT));
            if let Err(error) = &planned {
                // Nothing was sent when the connection failed, or while the
                // request permission of the claim is still unused.
                let released = if *error == PlanError::Unavailable(inference::NOT_CONNECTED) {
                    self.board.release_unsent_auto_triage(&claim)
                } else if too_large {
                    Ok(false)
                } else {
                    self.board.defer_auto_triage(&claim)
                };
                if released.map_err(|err| err.to_string())? {
                    if *error != PlanError::Busy {
                        self.notify_project_once(
                            &format!("triage:{project_id}"),
                            &format!("Automatic triage in this project waits: {error}"),
                        );
                    }
                    // A spending limit can apply to one card only.
                    if *error == PlanError::Denied(inference::SPENDING_LIMIT) {
                        continue;
                    }
                    break;
                }
            }
            let recorded = match planned {
                Ok(decision) => self.board.apply_auto_triage(&claim, &decision),
                Err(error) => self.board.fail_auto_triage(
                    &claim,
                    match error {
                        PlanError::Denied(reason) => Failure::Denied(reason),
                        PlanError::Unavailable(reason) => Failure::Unavailable(reason),
                        PlanError::InvalidDecision(reason) => Failure::InvalidDecision(reason),
                        PlanError::Uncertain | PlanError::Busy => Failure::Interrupted,
                    },
                ),
            };
            if let Err(error) = recorded {
                self.report_triage_error(project_id, &error.to_string());
            }
            // Do not turn a burst of new cards into an inference burst. A card
            // that is too large sends nothing.
            if !too_large {
                return Ok(true);
            }
        }
        Ok(false)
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
    use tiny_http::{Response, Server};

    /// The limit of a wait for something that must come.
    const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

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
                if let Some(request) = servers[1].recv_timeout(TEST_WAIT).unwrap() {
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
                    .recv_timeout(TEST_WAIT)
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

    #[test]
    fn startup_settles_an_orphaned_triage_claim_once() {
        let dir = Controller::scratch("auto-triage-orphan");
        let c = Controller::open_fixture(&dir, 1).unwrap();
        let project = c.board.create_project("Orphan").unwrap().id;
        let card = c
            .board
            .create_triage_card(&project, "Show total", "Show the count", 0)
            .unwrap();
        drop(c.board.claim_auto_triage(&card).unwrap().unwrap());
        drop(c);
        let failed = |c: &Controller| {
            c.board
                .events(&card.id)
                .unwrap()
                .into_iter()
                .filter(|e| e.kind == "auto_triage.failed")
                .collect::<Vec<_>>()
        };
        for _ in 0..2 {
            let c = Controller::open_fixture(&dir, 1).unwrap();
            let events = failed(&c);
            assert_eq!(events.len(), 1, "{events:?}");
            assert_eq!(
                events[0].detail,
                "The controller stopped during automatic triage. The request may have run. It was not retried. Specify this card manually."
            );
            assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Triage);
            let notes = c.notifications.list(false).unwrap();
            assert_eq!(
                notes
                    .iter()
                    .filter(|n| n.card_id.as_deref() == Some(card.id.as_str())
                        && n.body.contains("Show total")
                        && n.body.contains("Specify"))
                    .count(),
                1,
                "{notes:?}"
            );
        }
    }

    #[test]
    fn one_failing_project_does_not_stop_triage_for_the_next() {
        let c = Controller::open_fixture(&Controller::scratch("auto-triage-isolation"), 1).unwrap();
        c.board.create_project("Broken").unwrap();
        c.board.create_project("Healthy").unwrap();
        let projects = c.board.projects().unwrap();
        let (broken, healthy) = (&projects[0].id, &projects[1].id);
        let mut cards = Vec::new();
        for project in [broken, healthy] {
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
        }
        drop(c.board.claim_auto_triage(&cards[0]).unwrap().unwrap());
        c.board
            .conn_for_events()
            .unwrap()
            .execute(
                "UPDATE auto_triage_claims SET result='not json' WHERE card_id=?1",
                [&cards[0].id],
            )
            .unwrap();
        c.sweep_auto_triage().unwrap();
        c.sweep_auto_triage().unwrap();
        // The healthy project reached its claim.
        assert!(c
            .board
            .events(&cards[1].id)
            .unwrap()
            .iter()
            .any(|e| e.kind == "auto_triage.claimed"));
        let notes = c.notifications.list(false).unwrap();
        assert_eq!(
            notes
                .iter()
                .filter(|n| n
                    .body
                    .starts_with("Automatic triage in this project failed"))
                .count(),
            1,
            "{notes:?}"
        );
    }

    #[test]
    fn a_failure_after_the_request_ends_the_pass() {
        let c = Controller::open_fixture(&Controller::scratch("auto-triage-one"), 1).unwrap();
        c.board.create_project("First").unwrap();
        c.board.create_project("Second").unwrap();
        let server = Server::http("127.0.0.1:0").unwrap();
        let provider = c
            .providers
            .create(
                "Triage fixture",
                ProviderKind::Local,
                "fixture",
                Some(&format!("http://{}/v1", server.server_addr())),
                AuthSource::None,
            )
            .unwrap();
        c.routes
            .upsert(&ModelRoute {
                key: "orchestrator".into(),
                project_id: None,
                primary: ModelTarget {
                    provider_id: provider.id,
                    model: "fixture".into(),
                },
                fallbacks: vec![],
            })
            .unwrap();
        for project in c.board.projects().unwrap() {
            c.board
                .set_project_settings(
                    &project.id,
                    &ProjectSettings {
                        auto_triage: true,
                        ..Default::default()
                    },
                )
                .unwrap();
            c.board
                .create_triage_card(&project.id, "Show total", "Show the count", 0)
                .unwrap();
        }
        c.board
            .conn_for_events()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER lost BEFORE INSERT ON card_specs
                 BEGIN SELECT RAISE(ABORT,'injected'); END;",
            )
            .unwrap();
        std::thread::scope(|scope| {
            let mock = scope.spawn(|| {
                let mut requests = 0;
                while let Some(request) = server.recv_timeout(TEST_WAIT).unwrap() {
                    requests += 1;
                    let plan = json!({"kind": "single", "specification": {
                        "goal": "Show total", "approach": "Sum rows", "acceptance_checks": ["Zero when empty"]
                    }});
                    request
                        .respond(Response::from_string(
                            json!({"choices": [{"message": {"content": plan.to_string()}, "finish_reason": "stop"}]})
                                .to_string(),
                        ))
                        .unwrap();
                }
                requests
            });
            c.sweep_auto_triage().unwrap();
            server.unblock();
            assert_eq!(mock.join().unwrap(), 1);
        });
    }

    fn triage_fixture(name: &str) -> (Controller, String, Server, String) {
        let c = Controller::open_fixture(&Controller::scratch(name), 1).unwrap();
        let project = c.board.create_project("Intake").unwrap().id;
        c.board
            .set_project_settings(
                &project,
                &ProjectSettings {
                    auto_triage: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let server = Server::http("127.0.0.1:0").unwrap();
        let provider = c
            .providers
            .create(
                "Triage fixture",
                ProviderKind::Local,
                "fixture",
                Some(&format!("http://{}/v1", server.server_addr())),
                AuthSource::None,
            )
            .unwrap()
            .id;
        c.routes
            .upsert(&ModelRoute {
                key: "orchestrator".into(),
                project_id: None,
                primary: ModelTarget {
                    provider_id: provider.clone(),
                    model: "fixture".into(),
                },
                fallbacks: vec![],
            })
            .unwrap();
        (c, project, server, provider)
    }

    fn sweep_with_reply(c: &Controller, server: &Server) -> usize {
        std::thread::scope(|scope| {
            let mock = scope.spawn(|| {
                let mut requests = 0;
                while let Some(request) = server.recv_timeout(TEST_WAIT).unwrap() {
                    requests += 1;
                let plan = json!({"kind": "single", "specification": {
                    "goal": "Show total", "approach": "Sum rows", "acceptance_checks": ["Zero when empty"]
                }});
                request
                    .respond(Response::from_string(
                        json!({"choices": [{"message": {"content": plan.to_string()}, "finish_reason": "stop"}]})
                            .to_string(),
                    ))
                    .unwrap();
                }
                requests
            });
            c.sweep_auto_triage().unwrap();
            server.unblock();
            mock.join().unwrap()
        })
    }

    fn triage_failures(c: &Controller, card: &str) -> usize {
        c.board
            .events(card)
            .unwrap()
            .iter()
            .filter(|e| e.kind == "auto_triage.failed")
            .count()
    }

    #[test]
    fn triage_and_dispatch_each_tell_the_operator_once_why_they_wait() {
        // No model is configured, so no request can start.
        let c = Controller::open_fixture(&Controller::scratch("auto-triage-notes"), 1).unwrap();
        let project = c.board.create_project("Intake").unwrap().id;
        c.board
            .set_project_settings(
                &project,
                &ProjectSettings {
                    auto_triage: true,
                    auto_dispatch: true,
                    offline: true,
                    ..Default::default()
                },
            )
            .unwrap();
        c.board
            .create_triage_card(&project, "Show total", "Show the count", 0)
            .unwrap();
        let c = std::sync::Arc::new(c);
        for _ in 0..3 {
            c.sweep_auto_triage().unwrap();
            c.sweep_auto_work().unwrap();
        }
        let notes = c.notifications.list(false).unwrap();
        for start in [
            "Automatic triage in this project waits",
            "Automatic dispatch skipped this project",
        ] {
            let found = notes.iter().filter(|n| n.body.starts_with(start)).count();
            assert_eq!(found, 1, "{notes:?}");
        }
    }

    #[test]
    fn paused_provider_keeps_the_card_for_a_later_pass() {
        let (c, project, server, provider) = triage_fixture("auto-triage-paused");
        let card = c
            .board
            .create_triage_card(&project, "Show total", "Show the count", 0)
            .unwrap();
        c.gate.set_limit(&provider, Some(0)).unwrap();
        c.sweep_auto_triage().unwrap();
        c.sweep_auto_triage().unwrap();
        assert!(server.try_recv().unwrap().is_none());
        assert_eq!(triage_failures(&c, &card.id), 0);
        c.gate.set_limit(&provider, Some(1)).unwrap();
        assert_eq!(sweep_with_reply(&c, &server), 1);
        assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Todo);
    }

    #[test]
    fn a_blocked_card_does_not_stop_the_pass_for_the_others() {
        let (c, project, server, _) = triage_fixture("auto-triage-blocked");
        let create = |title: &str, body: &str, priority| {
            c.board
                .create_triage_card(&project, title, body, priority)
                .unwrap()
        };
        let limited = create("Limited", "Show the count", 2);
        let large = create("Large", &"x".repeat(17 * 1024), 1);
        let good = create("Good", "Show the count", 0);
        c.board
            .save_card_spending(
                &limited.id,
                &crate::spending::CardLimit {
                    limit_usd: Some(0.0),
                },
            )
            .unwrap();
        assert_eq!(sweep_with_reply(&c, &server), 1);
        assert_eq!(c.board.card(&good.id).unwrap().status, CardStatus::Todo);
        assert_eq!(triage_failures(&c, &large.id), 1);
        assert_eq!(triage_failures(&c, &limited.id), 0);
    }

    #[test]
    fn a_refused_connection_keeps_the_card_for_a_later_pass() {
        use crate::chat_tools::provider_recovery_tests::{paused_listener, start_listener};
        let (c, project, _unused, provider) = triage_fixture("auto-triage-refused");
        let (socket, endpoint) = paused_listener();
        let mut config = c.providers.get(&provider).unwrap().unwrap();
        config.endpoint = Some(endpoint);
        c.providers.upsert(&config).unwrap();
        let card = c
            .board
            .create_triage_card(&project, "Show total", "Show the count", 0)
            .unwrap();
        c.sweep_auto_triage().unwrap();
        assert_eq!(triage_failures(&c, &card.id), 0);
        assert_eq!(c.usage.summary_all().unwrap().cost, Some(0.0));
        let server = start_listener(socket);
        assert_eq!(sweep_with_reply(&c, &server), 1);
        assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Todo);
    }
}
