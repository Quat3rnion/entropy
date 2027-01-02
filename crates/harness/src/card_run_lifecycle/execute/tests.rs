use super::*;

#[cfg(test)]
mod restart_tests {
    use super::*;
    use crate::controller::Controller;
    use crate::fixture::DisposableRepo;
    use serde_json::json;

    #[test]
    fn a_queue_row_removed_during_preflight_does_not_start_a_card() {
        let repo = DisposableRepo::new("dispatch-queue-cancel");
        let c = Arc::new(
            Controller::open_fixture(&Controller::scratch("dispatch-queue-cancel"), 1).unwrap(),
        );
        let project = c.board.create_project("Queue cancellation").unwrap();
        crate::git_projects::locate(&c.board, &project.id, repo.root.to_str().unwrap()).unwrap();
        let card = c.board.create_card(&project.id, "run", "", 0, &[]).unwrap();
        c.board.ready(&card.id).unwrap();
        let item = c
            .queue
            .enqueue("provider", "card", &card.id, &project.id)
            .unwrap();
        let duplicate = c.clone();
        let id = item.id.clone();
        BEFORE_DISPATCH_RESERVATION.with(|hook| {
            hook.replace(Some(Box::new(move || {
                assert!(duplicate.queue.remove(&id).unwrap());
            })))
        });
        let result = run_dispatched_card(
            &c,
            &card.id,
            "attempt-canceled-queue",
            None,
            Some(&item.id),
            true,
            &|| {},
        );
        assert!(result.is_err(), "{result:?}");
        assert!(c.board.attempts(&card.id).unwrap().is_empty());
        assert_eq!(c.board.card(&card.id).unwrap().status, CardStatus::Ready);
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn dispatch_unwind_closes_the_attempt_without_replaying_work() {
        let repo = DisposableRepo::new("dispatch-panic");
        let c = Controller::open_fixture(&Controller::scratch("dispatch-panic"), 1).unwrap();
        let project = c.board.create_project("Dispatch panic").unwrap();
        crate::git_projects::locate(&c.board, &project.id, repo.root.to_str().unwrap()).unwrap();
        let card = c.board.create_card(&project.id, "run", "", 0, &[]).unwrap();
        c.board.ready(&card.id).unwrap();
        let outcome =
            run_dispatched_card(&c, &card.id, "attempt-panicked", None, None, true, &|| {
                panic!("fixture worker panic after claim");
            })
            .unwrap();
        assert_eq!(outcome.status, "worker_interrupted", "{outcome:?}");
        assert_eq!(
            outcome.error.as_deref(),
            Some("fixture worker panic after claim")
        );
        assert!(c.board.attempts(&card.id).unwrap()[0].finished_at.is_some());
        assert_eq!(
            c.lifecycle
                .run_for_attempt("attempt-panicked")
                .unwrap()
                .unwrap()
                .terminal,
            Some(TerminalKind::Blocked)
        );
    }

    #[test]
    fn dispatch_refuses_a_provider_disabled_after_admission() {
        refuses_disabled_provider(false);
    }

    #[test]
    fn dispatch_refuses_a_provider_disabled_during_context_setup() {
        refuses_disabled_provider(true);
    }

    fn refuses_disabled_provider(late: bool) {
        use crate::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
        use std::sync::atomic::{AtomicBool, Ordering};
        let repo = DisposableRepo::new("dispatch-provider-snapshot");
        let c = Controller::open_fixture(&Controller::scratch("dispatch-provider-snapshot"), 1)
            .unwrap();
        let project = c.board.create_project("Dispatch snapshot").unwrap();
        crate::git_projects::locate(&c.board, &project.id, repo.root.to_str().unwrap()).unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let provider = c
            .providers
            .create_with_protocol(
                "local",
                ProviderKind::Local,
                "fixture",
                Some(&format!("http://{}", server.server_addr())),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap();
        let requested = AtomicBool::new(false);
        let card = c.board.create_card(&project.id, "run", "", 0, &[]).unwrap();
        c.board.ready(&card.id).unwrap();
        let outcome = std::thread::scope(|threads| {
            threads.spawn(|| {
                if let Some(request) = server.recv_timeout(Duration::from_secs(10)).unwrap() {
                    requested.store(true, Ordering::Release);
                    request
                        .respond(tiny_http::Response::from_string(
                            r#"{"choices":[{"message":{"content":"fixture"}}]}"#,
                        ))
                        .unwrap();
                }
            });
            run_dispatched_card(
                &c,
                &card.id,
                "attempt-provider-snapshot",
                None,
                None,
                true,
                &|| {
                    let mut edited = provider.clone();
                    edited.enabled = false;
                    let providers = c.providers.clone();
                    let disable = move || providers.upsert(&edited).map(|_| ()).unwrap();
                    if late {
                        BEFORE_MODEL_CONTEXT.with(|hook| hook.replace(Some(Box::new(disable))));
                    } else {
                        disable();
                    }
                },
            )
            .unwrap()
        });
        assert!(
            !requested.load(Ordering::Acquire),
            "sent to the disabled provider: {outcome:?}"
        );
        assert_eq!(outcome.status, "failed", "{outcome:?}");
        assert!(
            outcome
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("provider changed or was disabled"),
            "{outcome:?}"
        );
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ProviderChange {
        None,
        WorkerCommit,
        GoOffline,
        RenewOAuth,
    }

    fn run_autonomous_with_provider_error(
        status: u16,
        body: &str,
        recover: bool,
        sweep: bool,
        change: ProviderChange,
    ) -> (CardRunOutcome, Option<crate::board::Block>, Vec<String>) {
        use crate::agents::{AgentDefinition, AgentScope};
        use crate::model_routing::ModelRoute;
        use crate::profiles::ProfileConfig;
        use crate::provider_config::{AuthSource, ProviderKind};
        use std::sync::atomic::{AtomicBool, Ordering};
        use tiny_http::{Response, Server};

        let repo = DisposableRepo::new("autonomous-provider");
        let c = Controller::open_fixture(&Controller::scratch("autonomous-provider"), 1).unwrap();
        let project = c.board.create_project("Local worker fixture").unwrap().id;
        crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
        let reviewer = AgentDefinition {
            name: "independent-reviewer".into(),
            soul_md: String::new(),
            system_prompt: "Review the candidate.".into(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec![],
            scope: AgentScope::Project(project.clone()),
        };
        c.agents.upsert(&reviewer).unwrap();
        let profile = c
            .save_profile(
                &project,
                None,
                ProfileConfig {
                    name: "Reviewer".into(),
                    agent: Some(reviewer.name),
                    ..Default::default()
                },
            )
            .unwrap();
        let settings = ProjectSettings {
            auto_triage: true,
            auto_review_binding: Some(c.auto_review_identity(&project, &profile.id).unwrap().2),
            auto_review_profile: Some(profile.id),
            local_only: matches!(change, ProviderChange::None | ProviderChange::WorkerCommit),
            verification_command: Some("test -f app.rs".into()),
            ..Default::default()
        };
        c.board.set_project_settings(&project, &settings).unwrap();
        let card = c
            .board
            .create_triage_card(&project, "Fix total", "Sum the fixture rows.", 0)
            .unwrap();
        let triage = c.board.claim_auto_triage(&card).unwrap().unwrap();
        let decision = crate::auto_triage::decision::Decision::parse(
            r#"{"kind":"single","specification":{"goal":"Fix total","approach":"Sum rows","acceptance_checks":["Total is correct"]}}"#,
        )
        .unwrap();
        c.board.apply_auto_triage(&triage, &decision).unwrap();
        let server = Server::http("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", server.server_addr());
        if change == ProviderChange::RenewOAuth {
            crate::provider_oauth::use_mock(&c.providers, &origin);
        }
        let target = |name: &str| {
            let (endpoint, auth) = if name == "first" && change == ProviderChange::RenewOAuth {
                (
                    origin.clone(),
                    AuthSource::OAuth {
                        preset: "qwen_code".into(),
                        context: None,
                    },
                )
            } else {
                (format!("{origin}/{name}"), AuthSource::None)
            };
            let mut provider = c
                .providers
                .create(
                    name,
                    if matches!(change, ProviderChange::None | ProviderChange::WorkerCommit) {
                        ProviderKind::Local
                    } else {
                        ProviderKind::Hosted
                    },
                    name,
                    Some(&endpoint),
                    auth.clone(),
                )
                .unwrap();
            // The restart tests exercise the retry path, so the fixture
            // states the retry budget it relies on; an unset policy means one
            // attempt.
            provider.max_retries = Some(4);
            c.providers.upsert(&provider).unwrap();
            if auth.oauth_preset().is_some() {
                c.providers
                    .install_oauth_tokens(
                        &provider,
                        &endpoint,
                        auth,
                        &crate::provider_oauth::Tokens {
                            access: "initial-access".into(),
                            refresh: Some("initial-refresh".into()),
                            expires_at: None,
                        },
                    )
                    .unwrap();
            }
            ModelTarget {
                provider_id: provider.id,
                model: provider.model,
            }
        };
        let primary = target("first");
        let primary_id = primary.provider_id.clone();
        c.routes
            .upsert(&ModelRoute {
                key: card.id.clone(),
                project_id: Some(project.clone()),
                primary,
                fallbacks: vec![target("alternate")],
            })
            .unwrap();
        if sweep {
            let api = crate::server::Api::new(std::sync::Arc::new(
                Controller::open_fixture(&c.dir, 1).unwrap(),
            ));
            let (code, detail) = api.handle(
                "PUT",
                &format!("/api/cards/{}/execution", card.id),
                r#"{"auto_max_attempts":1}"#,
            );
            assert_eq!(code, 200, "{detail}");
        }
        let finished = AtomicBool::new(false);
        let (result, requests) = std::thread::scope(|scope| {
            let handle = scope.spawn(|| {
                let mut paths = Vec::new();
                while !finished.load(Ordering::Acquire) {
                    let Some(mut request) = server.recv_timeout(Duration::from_millis(50)).unwrap()
                    else {
                        continue;
                    };
                    let path = request.url().to_owned();
                    std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
                    // A successful worker must make an edit before finishing.
                    // OAuth refresh happens between that edit and its summary.
                    let edit = || Response::from_string(r#"{"choices":[{"message":{"tool_calls":[{"id":"call","type":"function","function":{"name":"attributed_edit","arguments":"{\"path\":\"app.rs\",\"old_string\":\"a + b\",\"new_string\":\"[a, b].into_iter().sum()\"}"}}]}}]}"#);
                    let mut response = if change == ProviderChange::RenewOAuth && path == "/api/oauth/token" {
                        Response::from_string(r#"{"access_token":"renewed-access","refresh_token":"rotated-refresh","expires_in":3600}"#)
                    } else if change == ProviderChange::RenewOAuth && path == "/chat/completions" && paths.is_empty() {
                        assert!(request.headers().iter().any(|h| h.field.equiv("Authorization") && h.value.as_str() == "Bearer initial-access"));
                        c.providers.expire_oauth_fixture_token(&primary_id);
                        edit()
                    } else if path.starts_with("/first/")
                        && (!recover || paths.is_empty())
                    {
                        Response::from_string(body.to_owned()).with_status_code(status)
                    } else if path.starts_with("/first/") && paths.len() == 1 {
                        edit()
                    } else {
                        if change == ProviderChange::WorkerCommit && paths.len() == 2 {
                            let (path, ..) = c.forge.worktree_get(&card.id).unwrap().unwrap();
                            let tree = DisposableRepo::wrap(path.into());
                            tree.git_ok(&["commit", "-qm", "worker edit", "--", "app.rs"]);
                        }
                        if change == ProviderChange::RenewOAuth && path == "/chat/completions" {
                            assert!(request.headers().iter().any(|h| h.field.equiv("Authorization") && h.value.as_str() == "Bearer renewed-access"));
                        }
                        Response::from_string(
                            r#"{"choices":[{"message":{"content":"The model returned text."}}]}"#,
                        )
                    };
                    let change_policy = change == ProviderChange::GoOffline && paths.is_empty();
                    if change_policy {
                        response = response.with_header(
                            tiny_http::Header::from_bytes("Retry-After", "3").unwrap(),
                        );
                    }
                    paths.push(path);
                    let _ = request.respond(response);
                    if change_policy {
                        // The rejected POST releases its provider permit before
                        // backing off. Change policy while that retry is pending.
                        let deadline = std::time::Instant::now() + Duration::from_secs(60);
                        while c.gate.status(&primary_id).unwrap().in_flight != 0 {
                            assert!(std::time::Instant::now() < deadline);
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        c.board
                            .set_project_settings(
                                &project,
                                &ProjectSettings {
                                    offline: true,
                                    ..settings.clone()
                                },
                            )
                            .unwrap();
                    }
                }
                paths
            });
            let result = if sweep {
                let run = || c.auto_sweep_project(&project, &settings, &Default::default());
                let first = run();
                let unblocked = c.board.unblock_card(&card.id);
                let second = run();
                finished.store(true, Ordering::Release);
                let paths = handle.join().unwrap();
                let first = first.unwrap().pop().expect("quota run");
                assert_eq!(first.status, "failed", "{first:?}");
                assert!(first
                    .error
                    .as_deref()
                    .unwrap()
                    .contains("usage or billing limit"));
                let blocks = c.board.blocks(&card.id).unwrap();
                assert_eq!(blocks.len(), 1, "{blocks:?}");
                assert!(!c
                    .notifications
                    .list(false)
                    .unwrap()
                    .iter()
                    .any(|note| note.title == "Circuit breaker"));
                unblocked.unwrap();
                return (
                    Ok(second
                        .unwrap()
                        .pop()
                        .expect("no new run after unblocking quota")),
                    paths,
                );
            } else {
                run_card_autonomous(
                    &c,
                    &card.id,
                    &CardRunPolicy::default(),
                    &settings,
                    &RunClaim::default(),
                )
            };
            finished.store(true, Ordering::Release);
            (result, handle.join().unwrap())
        });
        let result = result.unwrap();
        if change == ProviderChange::WorkerCommit {
            let base = repo.head();
            assert_eq!(result.checks["base_revision"], base);
            let candidate = result.checks["candidate_revision"].as_str().unwrap();
            assert_eq!(
                crate::verifier::git(&repo.root, &["rev-parse", &format!("{candidate}^")]).unwrap(),
                base
            );
            assert!(
                crate::verifier::git(&repo.root, &["show", &format!("{candidate}:app.rs")])
                    .unwrap()
                    .contains("into_iter().sum()")
            );
        }
        (result, c.board.blocks(&card.id).unwrap().pop(), requests)
    }

    #[test]
    fn worker_commit_does_not_move_the_verification_base() {
        let (result, _, _) = run_autonomous_with_provider_error(
            503,
            "fixture unavailable",
            true,
            false,
            ProviderChange::WorkerCommit,
        );
        assert_eq!(result.card_state, CardStatus::Review, "{result:?}");
    }

    #[test]
    fn autonomous_worker_retries_transient_failure_on_the_admitted_target() {
        let (result, block, requests) = run_autonomous_with_provider_error(
            503,
            "fixture provider unavailable",
            true,
            false,
            ProviderChange::None,
        );
        // Rejected request, successful retry with edit, then summary.
        assert_eq!(requests, ["/first/chat/completions"; 3], "{result:?}");
        assert_eq!(result.card_state, CardStatus::Review, "{result:?}");
        assert!(result.error.is_none(), "{result:?}");
        assert!(block.is_none(), "{block:?}");
    }

    #[test]
    fn autonomous_worker_blocks_on_quota_without_using_a_mutable_fallback() {
        let (result, block, requests) = run_autonomous_with_provider_error(
            403,
            r#"{"error":{"message":"Your credit balance is too low. fixture-private"}}"#,
            false,
            false,
            ProviderChange::None,
        );
        assert_eq!(requests, ["/first/chat/completions"], "{result:?}");
        let block = block.unwrap();
        assert_eq!(json!(block.kind), "provider_quota");
        assert!(
            block
                .reason
                .contains("Provider first model first: usage or billing limit reached"),
            "{block:?}"
        );
        assert!(!block.reason.contains("fixture-private"));
    }

    #[test]
    fn review_auto_sweep_preserves_quota_block_and_runs_after_unblock() {
        let (result, block, requests) = run_autonomous_with_provider_error(
            402,
            "insufficient credits",
            true,
            true,
            ProviderChange::None,
        );
        assert_eq!(result.card_state, CardStatus::Review, "{result:?}");
        assert_eq!(json!(block.unwrap().kind), "provider_quota");
        assert_eq!(requests, ["/first/chat/completions"; 3]);
    }

    #[test]
    fn review_autonomous_resend_stops_after_project_goes_offline() {
        let (result, _, requests) =
            run_autonomous_with_provider_error(503, "", true, false, ProviderChange::GoOffline);
        assert_eq!(requests, ["/first/chat/completions"], "{result:?}");
        assert!(
            result
                .error
                .as_deref()
                .is_some_and(|error| error.contains("inputs changed")),
            "{result:?}"
        );
    }

    #[test]
    fn autonomous_worker_renews_the_same_oauth_sign_in_between_tool_turns() {
        let (result, block, requests) =
            run_autonomous_with_provider_error(200, "", false, false, ProviderChange::RenewOAuth);
        assert_eq!(
            requests,
            ["/chat/completions", "/api/oauth/token", "/chat/completions"],
            "{result:?}"
        );
        assert_eq!(result.card_state, CardStatus::Review, "{result:?}");
        assert!(block.is_none(), "{block:?}");
    }

    #[test]
    fn a_live_attempt_does_not_enroll_its_worktree_again_after_restart() {
        let dir = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!(
                "card-run-restart-worktree-{}",
                uuid::Uuid::new_v4()
            ));
        std::fs::create_dir_all(dir.join("checkout")).unwrap();
        let repo = DisposableRepo::wrap(dir.join("checkout"));
        repo.git_ok(&["init", "-q"]);
        repo.git_ok(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@entropy.local",
            "commit",
            "--allow-empty",
            "-qm",
            "baseline",
        ]);
        let controller = Arc::new(Controller::open_fixture(&dir.join("state"), 1).unwrap());
        let project = controller.board.create_project("Card run").unwrap();
        crate::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
            .unwrap();
        let card = controller
            .board
            .create_card(&project.id, "Run", "", 0, &[])
            .unwrap();
        let (status, body) = crate::server::Api::new(controller.clone()).handle(
            "PUT",
            &format!("/api/cards/{}/execution", card.id),
            &json!({"worktree": true, "revision": 0}).to_string(),
        );
        assert_eq!(status, 200, "{body}");
        controller.board.ready(&card.id).unwrap();
        let attempt = "attempt-before-worker-projection";
        assert!(controller
            .dispatcher
            .claim_card_run(
                &project.id,
                &card.id,
                attempt,
                &controller.lifecycle,
                None,
                false
            )
            .unwrap()
            .is_some());
        assert!(controller
            .lifecycle
            .run_for_attempt(attempt)
            .unwrap()
            .is_none());
        let reserved = controller.board.attempts(&card.id).unwrap()[0].reserved_at;
        drop(controller);

        let controller = Controller::open_fixture(&dir.join("state"), 1).unwrap();
        assert_eq!(
            controller
                .lifecycle
                .run_for_attempt(attempt)
                .unwrap()
                .unwrap()
                .last_heartbeat,
            reserved,
        );
        // Startup closes the attempt that no worker can still hold. Only
        // Linux and Android can prove that.
        let recovers = cfg!(any(target_os = "linux", target_os = "android"));
        assert_eq!(
            controller.board.card(&card.id).unwrap().status,
            if recovers {
                crate::board::CardStatus::Blocked
            } else {
                crate::board::CardStatus::Running
            }
        );
        assert_eq!(
            controller.board.attempts(&card.id).unwrap()[0]
                .finished_at
                .is_some(),
            recovers
        );
        assert!(controller.forge.worktree_get(&card.id).unwrap().is_none());
        drop(controller);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rework_ready_feedback_with_every_finding_reaches_the_next_attempt_brief() {
        use rusqlite::params;
        let c = Controller::open_fixture(&Controller::scratch("rework-brief"), 1).unwrap();
        let project = c.board.create_project("Rework brief").unwrap();
        let card = c
            .board
            .create_card(&project.id, "Rework", "Fix every finding.", 0, &[])
            .unwrap();
        let board = &c.board;
        let insert = |id: &str| {
            board
                .insert_attempt(&crate::board::Attempt {
                    id: id.into(),
                    card_id: card.id.clone(),
                    reserved_at: chrono::Utc::now(),
                    finished_at: None,
                })
                .unwrap();
        };
        insert("attempt-reviewed");
        let findings: Vec<String> = (1..=6).map(|n| format!("finding-{n}")).collect();
        let mut feedback = String::from("Review requested changes:\nFix every finding.");
        for (index, text) in findings.iter().enumerate() {
            feedback.push_str(&format!("\n\nsrc/lib.rs:{} — Operator: {text}", index + 1));
        }
        let detail = json!({
            "reviewer": "Operator",
            "rationale": "Fix every finding.",
            "to": CardStatus::Ready,
            "attempt_id": "attempt-reviewed",
            "feedback": feedback,
        })
        .to_string();
        board
            .conn_for_events()
            .unwrap()
            .execute(
                "INSERT INTO events (at, card_id, kind, detail) VALUES (?1, ?2, ?3, ?4)",
                params![
                    chrono::Utc::now().to_rfc3339(),
                    card.id,
                    "auto_review.rework_ready",
                    detail
                ],
            )
            .unwrap();
        // The next worker's reservation closes the previous attempt and
        // builds the brief from the recorded feedback.
        insert("attempt-rework");
        let summary = previous_attempts(board, &card.id, "attempt-rework").unwrap();
        assert!(summary.contains("Fix every finding."), "{summary}");
        for text in &findings {
            assert!(
                summary.contains(text.as_str()),
                "brief misses {text}: {summary}"
            );
        }
    }
}

#[cfg(test)]
mod check_record_tests {
    use super::*;
    use crate::verifier::{CheckOutcome, FailedExcerpts, Verification};

    fn verified(
        web_checks: Option<(CheckOutcome, CheckOutcome)>,
        shared_tree: CheckOutcome,
    ) -> Result<
        (
            Verification,
            FailedExcerpts,
            Option<crate::verifier::CandidatePatch>,
        ),
        String,
    > {
        Ok((
            Verification {
                card_id: "card".into(),
                base_revision: "base".into(),
                candidate_revision: "candidate".into(),
                regression_command: "true".into(),
                base: CheckOutcome::Passed,
                candidate: CheckOutcome::Passed,
                shared_tree,
                dirty_false_positive: false,
                sandbox_notices: Vec::new(),
            },
            FailedExcerpts {
                web_checks,
                ..Default::default()
            },
            None,
        ))
    }

    #[test]
    fn web_only_and_failed_setup_record_a_shared_tree_that_did_not_run() {
        let sandbox = crate::sandbox::Sandbox::default();
        let web = Some((CheckOutcome::Passed, CheckOutcome::Passed));
        let checks = verification_checks(&verified(web, CheckOutcome::NotRun), &sandbox);
        assert_eq!(checks["shared_tree"], "not_run");
        let checks = verification_checks(&Err("no checkout".into()), &sandbox);
        assert_eq!(checks["shared_tree"], "not_run");
        let checks = verification_checks(&verified(None, CheckOutcome::Failed), &sandbox);
        assert_eq!(checks["shared_tree"], "failed");
    }

    #[test]
    fn a_rework_records_a_shared_tree_that_did_not_run() {
        let repo = crate::fixture::DisposableRepo::new("rework-checks");
        let base = repo.head();
        repo.write("app.rs", "predecessor\n");
        repo.git_ok(&["commit", "-am", "predecessor"]);
        let ws = repo.workspace();
        ws.apply_command_output("card", "app.rs", "worker", "final\n")
            .unwrap();
        let mut sandbox = crate::sandbox::Sandbox::default();
        sandbox.settings.sandbox.mode = crate::sandbox::Mode::Off;
        let result = crate::verifier::verify_rework(
            &repo,
            "card",
            &ws.deltas_for("card"),
            "true",
            &sandbox,
            &base,
            &repo.head(),
            None,
        );
        let checks = verification_checks(&result, &sandbox);
        assert_eq!(checks["regression"], "passed", "{checks}");
        assert_eq!(checks["shared_tree"], "not_run");
    }
}

#[cfg(test)]
mod forge_text_tests {
    use super::*;
    use crate::controller::Controller;
    use crate::fixture::DisposableRepo;
    use crate::forge_feed::{EventKind, FeedForge, FeedSettings, Item, Observation, RemoteEvent};
    use crate::forge_store::{link_payload, ForgeLinkKind};

    /// `true` when the access lookup gets no answer.
    #[derive(Default)]
    struct Feed(std::sync::atomic::AtomicBool);

    impl FeedForge for Feed {
        fn poll(
            &self,
            _: &Item,
            _: chrono::DateTime<chrono::Utc>,
        ) -> Result<Observation, crate::forge::ForgeError> {
            Ok(Observation {
                identity: "entropy".into(),
                events: vec![RemoteEvent {
                    id: "r1".into(),
                    kind: EventKind::ChangesRequested,
                    author: Some("helper".into()),
                    bot: false,
                    write_access: Some(true),
                    access_pending: None,
                    url: "https://github.com/example/project/pull/7#r1".into(),
                    text: "Rename the field".into(),
                    at: chrono::Utc::now() + chrono::TimeDelta::seconds(1),
                }],
                state: None,
                incomplete: false,
            })
        }

        fn people(&self, _: &Item) -> Result<Vec<String>, crate::forge::ForgeError> {
            Ok(vec![])
        }

        fn validate_user(&self, _: &Item, name: &str) -> Result<String, crate::forge::ForgeError> {
            Ok(name.into())
        }

        fn write_access(
            &self,
            _: &Item,
            _: &str,
        ) -> Result<Option<bool>, crate::forge::ForgeError> {
            if self.0.load(std::sync::atomic::Ordering::SeqCst) {
                Err(crate::forge::ForgeError::Read("unavailable".into()))
            } else {
                Ok(Some(true))
            }
        }
    }

    /// A finished card that review feedback returned to Ready.
    fn fixture() -> (Arc<Controller>, String, String, DisposableRepo) {
        fixture_with(Arc::default())
    }

    fn fixture_with(feed: Arc<Feed>) -> (Arc<Controller>, String, String, DisposableRepo) {
        let repo = DisposableRepo::new("forge-text");
        let c = Arc::new(
            Controller::open_fixture(&Controller::scratch("forge-text"), 2)
                .unwrap()
                .with_feed_forge(feed),
        );
        let project = c.board.create_project("text").unwrap().id;
        crate::git_projects::locate(&c.board, &project, repo.root.to_str().unwrap()).unwrap();
        let card = c
            .board
            .create_card(&project, "Change", "Do the work", 1, &[])
            .unwrap()
            .id;
        c.forge
            .link(&link_payload(
                &card,
                &project,
                ForgeLinkKind::MergeRequest,
                "github.com/example/project",
                &serde_json::json!({"iid":7,"title":"Change","state":"opened",
                    "web_url":"https://github.com/example/project/pull/7"}),
            ))
            .unwrap();
        c.board.ready(&card).unwrap();
        c.board.mark_running(&card).unwrap();
        c.board.request_review(&card).unwrap();
        c.board.mark_done(&card).unwrap();
        c.sweep_forge_feed(chrono::Utc::now()).unwrap();
        assert_eq!(c.board.card(&card).unwrap().status, CardStatus::Ready);
        (c, project, card, repo)
    }

    #[test]
    fn a_setting_that_changes_after_the_reservation_stops_the_run() {
        let (c, project, card, _repo) = fixture();
        let duplicate = c.clone();
        BEFORE_FORGE_TEXT.with(|hook| {
            hook.replace(Some(Box::new(move || {
                let off = FeedSettings {
                    enabled: false,
                    ..Default::default()
                };
                duplicate.forge.save_feed_settings(&project, &off).unwrap();
            })))
        });
        let policy = CardRunPolicy {
            router_builder: Some(Box::new(|| {
                // An empty script fails the run if the model is called.
                crate::agent::InferenceRouter::new(vec![Box::new(
                    crate::agent::ScriptedModel::new(Vec::new()),
                )])
            })),
            ..Default::default()
        };
        let outcome = run_card(&c, &card, &policy).unwrap();
        assert_eq!(outcome.status, "blocked", "{:?}", outcome.error);
        assert_eq!(c.board.card(&card).unwrap().status, CardStatus::Blocked);
        let attempts = c.board.attempts(&card).unwrap();
        assert!(attempts.iter().all(|a| a.finished_at.is_some()));
        assert!(c.board.forge_text_reads(&card).unwrap().is_empty());
    }

    #[test]
    fn an_access_answer_that_goes_away_after_the_reservation_releases_the_run() {
        let feed = Arc::new(Feed::default());
        let (c, _, card, _repo) = fixture_with(feed.clone());
        let duplicate = c.clone();
        BEFORE_FORGE_TEXT.with(|hook| {
            hook.replace(Some(Box::new(move || {
                feed.0.store(true, std::sync::atomic::Ordering::SeqCst);
                duplicate
                    .sweep_forge_feed(chrono::Utc::now() + chrono::TimeDelta::minutes(6))
                    .unwrap();
            })))
        });
        let policy = CardRunPolicy {
            router_builder: Some(Box::new(|| {
                crate::agent::InferenceRouter::new(vec![Box::new(
                    crate::agent::ScriptedModel::new(Vec::new()),
                )])
            })),
            ..Default::default()
        };
        let outcome = run_card(&c, &card, &policy).unwrap();
        assert_eq!(outcome.status, "waiting_for_admission");
        assert_eq!(c.board.card(&card).unwrap().status, CardStatus::Ready);
        let attempts = c.board.attempts(&card).unwrap();
        assert!(attempts.iter().all(|a| a.finished_at.is_some()));
    }

    #[test]
    fn an_unknown_end_after_the_request_is_reported() {
        // `None`: a run of an older release, which counts as read.
        for sent in [Some(false), Some(true), None] {
            let (c, project, card, _repo) = fixture();
            let attempt = "attempt-forge-text";
            assert!(c.reserve_card(&project, &card, attempt).unwrap());
            if sent != Some(false) {
                c.board.record_forge_text_read(attempt).unwrap();
            }
            if sent.is_none() {
                let db = rusqlite::Connection::open(c.dir.join("board.db")).unwrap();
                let _ = db.execute("DELETE FROM forge_tracked_attempts", []);
            }
            let row = c.board.attempts(&card).unwrap().pop().unwrap();
            assert!(c.settle_attempt(&row, "unknown", None).unwrap());
            let noted = c
                .notifications
                .list(false)
                .unwrap()
                .iter()
                .any(|note| note.title == "Forge feedback may be unread");
            assert_eq!(noted, sent == Some(true), "{sent:?}");
        }
    }
}
