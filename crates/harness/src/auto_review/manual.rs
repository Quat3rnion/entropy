//! Explicit operator-run review of one verified candidate.
//!
//! The manual path reuses the automatic review's evidence, independence,
//! budget and verdict machinery, but it never requires the original
//! autonomous binding, never emits autonomous events, and fences the exact
//! attempt, revision and publication policy the operator confirmed.

use super::inference::{PreparedReview, ReviewError};
use crate::board::review::automation::ManualPreflight;
use crate::controller::Controller;
use crate::policy::Policy;
use crate::sessions::SessionStatus;
use serde_json::{json, Value};

const SESSION_GOAL: &str = "Independent candidate review";

impl Controller {
    #[cfg(test)]
    fn run_review_now(
        &self,
        card_id: &str,
        attempt_id: &str,
        candidate_revision: &str,
        publish_policy: &str,
    ) -> Result<Value, String> {
        self.run_review_as(
            card_id,
            attempt_id,
            candidate_revision,
            publish_policy,
            "local-operator",
            None,
            None,
        )
    }

    /// Run the configured reviewer once against the exact verified candidate
    /// and apply its verdict. `publish_policy` must match the review state's
    /// publication policy; a changed policy makes the action stale.
    pub(crate) fn run_review_as(
        &self,
        card_id: &str,
        attempt_id: &str,
        candidate_revision: &str,
        publish_policy: &str,
        actor: &str,
        confirmation: Option<&str>,
        retry: Option<&str>,
    ) -> Result<Value, String> {
        let expected_policy =
            Policy::from_key(publish_policy).ok_or("Select a valid publication policy.")?;
        let (admission, profile, agent) =
            self.manual_review_admission_for(card_id, attempt_id, candidate_revision)?;
        // Fence the operator-confirmed publication mode before any model I/O.
        if self
            .board
            .publication_mode(&admission.project_id)
            .map_err(|error| error.to_string())?
            != expected_policy
        {
            return Err("The publication policy changed. Review it before approving.".into());
        }
        let input = match self
            .board
            .manual_review_gate(&admission, retry)
            .map_err(|error| error.to_string())?
        {
            ManualPreflight::Ready(input) => input,
            ManualPreflight::Blocked(gate) => return Err(gate.message().to_owned()),
        };
        if let Some(previous) = retry {
            if !self
                .sessions
                .get(previous)
                .map_err(|error| error.to_string())?
                .is_some_and(|s| {
                    !matches!(s.status, SessionStatus::Running | SessionStatus::Waiting)
                })
            {
                return Err("The prior reviewer session is not terminal.".into());
            }
        }
        // A previous exception cannot authorize a new, potentially billed turn.
        let consent_scope = json!([actor, retry, publish_policy]).to_string();
        let prepared = match PreparedReview::prepare_manual(
            self,
            &admission,
            &profile,
            &agent,
            &input,
            &consent_scope,
            confirmation,
        )
        .map_err(|error| error.to_string())?
        {
            Ok(prepared) => prepared,
            Err(warning) => {
                return Ok(json!({
                    "error": "The patch may contain credentials. Confirm only if all matches are test data.",
                    "credential_warning": warning,
                }))
            }
        };

        // The definition lock may fence admission records, never model I/O.
        let reservation = self.with_current_autonomous_review_worker(&admission, || {
            let session = self
                .sessions
                .create_auto_review(
                    &admission.reviewer.agent_name,
                    &admission.project_id,
                    SESSION_GOAL,
                    &admission.reviewer.profile_id,
                )
                .map_err(|error| error.to_string())?;
            match self.board.claim_review(
                &admission,
                &session,
                confirmation.map(|_| actor),
                retry.map(|id| (id, actor)),
            ) {
                Ok(Some(claim)) => Ok(Some((session, claim))),
                Ok(None) => {
                    self.sessions
                        .set_status(&session.id, SessionStatus::Stopped)
                        .map_err(|error| error.to_string())?;
                    Ok(None)
                }
                Err(error) => {
                    let _ = self.sessions.set_status(&session.id, SessionStatus::Failed);
                    Err(error.to_string())
                }
            }
        })?;
        let Some((session, claim)) = reservation.flatten() else {
            return Err("The candidate or review binding changed. Reload and try again.".into());
        };
        let current = self.with_current_autonomous_review_worker(&admission, || {
            self.board
                .auto_review_claim_is_current(&claim)
                .map_err(|error| error.to_string())
        });
        let result = match current {
            Ok(Some(true)) => prepared
                .admit(self, &claim, &session)
                .and_then(|request| request.run()),
            _ => Err(ReviewError::Stale),
        };
        let status = match &result {
            Ok(_) => SessionStatus::Completed,
            Err(error) if error.is_uncertain() => SessionStatus::Unknown,
            Err(ReviewError::Stale) => SessionStatus::Stopped,
            Err(_) => SessionStatus::Failed,
        };
        if let Err(error) = self.sessions.set_status(&session.id, status) {
            self.board
                .abandon_auto_review(claim)
                .map_err(|error| error.to_string())?;
            return Err(error.to_string());
        }
        let Ok(verdict) = result else {
            let reason = result.unwrap_err().to_string();
            let recorded = self
                .board
                .finish_failed_review(claim, &reason)
                .map_err(|error| error.to_string())?;
            return Ok(json!({
                "status": recorded_status(&recorded),
                "message": if recorded == crate::board::review::automation::Projection::Stale {
                    "The reviewer result is unknown and the candidate changed; nothing was retried."
                } else {
                    &reason
                },
            }));
        };

        // No approval can precede the durable terminal session. Revalidate the
        // current definitions and the exact candidate inside the Board CAS.
        let mut pending = Some(claim);
        let applied = self.with_current_autonomous_review_worker(&admission, || {
            let terminal = self
                .sessions
                .get(&session.id)
                .map_err(|error| error.to_string())?
                .filter(|session| session.status == SessionStatus::Completed)
                .ok_or("The reviewer session is not completed.")?;
            let claim = pending.take().expect("the callback is called only once");
            self.board
                .apply_review(
                    claim,
                    &admission,
                    &terminal,
                    &verdict,
                    Some(expected_policy),
                )
                .map_err(|error| error.to_string())
        });
        if let Some(claim) = pending {
            self.board
                .abandon_auto_review(claim)
                .map_err(|error| error.to_string())?;
        }
        let Some((projection, reason)) = applied.map_err(|error| error.to_string())? else {
            return Err("The candidate or review binding changed. Reload and try again.".into());
        };
        if projection == crate::board::review::automation::Projection::Stale {
            return Err(reason.to_owned());
        }
        Ok(json!({
            "status": recorded_status(&projection),
            "message": reason,
        }))
    }
}

fn recorded_status(projection: &crate::board::review::automation::Projection) -> &'static str {
    use crate::board::review::automation::Projection;
    match projection {
        Projection::Done => "done",
        Projection::PublicationRequested => "publication_requested",
        Projection::ReworkPending => "rework_pending",
        Projection::NeedsOperator | Projection::Stale => "needs_operator",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{AgentDefinition, AgentScope};
    use crate::board::review::Candidate;
    use crate::model_routing::{ModelRoute, ModelTarget};
    use crate::profiles::ProfileConfig;
    use crate::provider_config::{AuthSource, ProviderKind};
    use crate::sandbox::ProjectSettings;
    use crate::verifier::CandidatePatch;
    use serde_json::json;
    use tiny_http::{Response, Server};

    /// The limit of a wait for something that must come.
    const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

    const BASE: &str = "0123456789abcdef0123456789abcdef01234567";
    const REVISION: &str = "123456789abcdef0123456789abcdef012345678";
    const LOCKED: &str = "cargo test --locked --quiet";
    const APPROVE: &str =
        r#"{"decision":"approve","rationale":"The operands were swapped.","findings":[]}"#;
    const BODY: &str = "Swap the operands in the addition helper and keep the tests green.";

    /// A recovered, non-autonomous candidate: no binding, no autonomous event,
    /// no saved spec acceptance, the stricter locked verification command, and
    /// the independent reviewer configured only after the worker ran.
    fn recovered_card(policy: Policy) -> (Controller, String, String, String, Server) {
        let c = Controller::open_fixture(&Controller::scratch("manual-review"), 1).unwrap();
        let project = c.board.create_project("Manual fixture").unwrap().id;
        let card = c
            .board
            .create_triage_card(&project, "Change addition", BODY, 0)
            .unwrap();
        c.board
            .specify_card(
                &card.id,
                "Change addition",
                "Edit the helper",
                "The operands are swapped.",
            )
            .unwrap();
        let attempt = c.dispatcher.dispatch(&project).unwrap().pop().unwrap();
        let patch = CandidatePatch {
            text: "diff --git a/app.rs b/app.rs\n--- a/app.rs\n+++ b/app.rs\n@@ -1 +1 @@\n-a + b\n+b + a\n".into(),
            truncated: false,
        };
        let checks = json!({
            "base_revision": BASE,
            "candidate_revision": REVISION,
            "command": LOCKED,
            "base": "failed",
            "regression": "passed",
        });
        assert_eq!(
            c.board
                .finish_card_run(
                    &attempt.id,
                    "{}",
                    None,
                    Some(Candidate {
                        patch: &patch,
                        revision: REVISION,
                        checks: &checks
                    })
                )
                .unwrap(),
            crate::board::CardStatus::Review
        );
        // The recovered shape: the saved spec acceptance is gone; the body
        // carries the requirements.
        c.board
            .conn_for_events()
            .unwrap()
            .execute("DELETE FROM card_specs WHERE card_id=?1", [&card.id])
            .unwrap();
        // The independent project specialist is configured after the worker ran.
        let reviewer = Server::http("127.0.0.1:0").unwrap();
        let provider = route(&c, &project, &reviewer, "manual-reviewer", "review-fixture");
        let definition = AgentDefinition {
            name: "manual-reviewer".into(),
            scope: AgentScope::Project(project.clone()),
            soul_md: String::new(),
            system_prompt: "Check the addition change.".into(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: vec![],
        };
        c.agents.upsert(&definition).unwrap();
        let profile = c
            .save_profile(
                &project,
                None,
                ProfileConfig {
                    name: "ManualReviewer".into(),
                    agent: Some(definition.name.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        c.board
            .set_project_settings(
                &project,
                &ProjectSettings {
                    auto_triage: false,
                    auto_review_profile: Some(profile.id.clone()),
                    auto_review_binding: Some(
                        c.auto_review_identity(&project, &profile.id).unwrap().2,
                    ),
                    ..Default::default()
                },
            )
            .unwrap();
        if policy != Policy::PatchOnly {
            c.board
                .update_project_configuration_and_policy(&project, Some(policy), |_, _, _| Ok(()))
                .unwrap();
        }
        assert_eq!(provider.is_empty(), false);
        (c, project, card.id, attempt.id, reviewer)
    }

    fn route(c: &Controller, project: &str, server: &Server, name: &str, model: &str) -> String {
        let provider = c
            .providers
            .create(
                name,
                ProviderKind::Local,
                model,
                Some(&format!("http://{}/v1", server.server_addr())),
                AuthSource::None,
            )
            .unwrap();
        c.routes
            .upsert(&ModelRoute {
                key: name.into(),
                project_id: Some(project.into()),
                primary: ModelTarget {
                    provider_id: provider.id.clone(),
                    model: model.into(),
                },
                fallbacks: vec![],
            })
            .unwrap();
        provider.id
    }

    fn respond(server: &Server, message: Value) -> Value {
        let mut request = server
            .recv_timeout(TEST_WAIT)
            .unwrap()
            .expect("the configured loopback model should receive a request");
        let mut body = String::new();
        request.as_reader().read_to_string(&mut body).unwrap();
        request
            .respond(Response::from_string(
                json!({"choices":[{"message":message}],"usage":{"prompt_tokens":11,"completion_tokens":7}})
                    .to_string(),
            ))
            .unwrap();
        serde_json::from_str(&body).unwrap()
    }

    fn events(c: &Controller, card: &str) -> Vec<crate::board::Event> {
        c.board.events(card).unwrap()
    }

    #[test]
    fn review_once_warns_before_sending_and_audits_only_the_approval() {
        let (c, _, card, attempt, reviewer) = recovered_card(Policy::PatchOnly);
        let patch = "diff --git a/test.rs b/test.rs\n--- a/test.rs\n+++ b/test.rs\n@@ -1 +1,2 @@ curl -H \"Authorization: Bearer $KEY\"\n-old\n+Bearer sk-test-fake-925\n+let fixture = \"sk-dummy\";\n";
        c.board
            .conn_for_events()
            .unwrap()
            .execute(
                "UPDATE review_candidates SET patch=?1 WHERE attempt_id=?2",
                rusqlite::params![json!({"text":patch,"truncated":false}).to_string(), attempt],
            )
            .unwrap();
        let api = crate::server::Api::new(std::sync::Arc::new(c));
        let path = format!("/api/cards/{card}/review/run");
        let run = |body: &Value| {
            let (code, response) = api.handle("POST", &path, &body.to_string());
            (code, serde_json::from_str::<Value>(&response).unwrap())
        };
        let mut body = json!({"attempt_id":attempt, "candidate_revision":REVISION, "publish_policy":"patch_only"});
        let (code, warning) = run(&body);
        assert_eq!(code, 409);
        let challenge = &warning["credential_warning"];
        assert_eq!(challenge["model"], "review-fixture", "{warning}");
        assert_eq!(challenge["hosted"], false);
        assert_eq!(
            challenge["locations"]
                .as_array()
                .unwrap()
                .iter()
                .map(|loc| loc["line"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [4, 6, 7]
        );
        assert_eq!(challenge["provider"], "manual-reviewer");
        assert!(!warning.to_string().contains("sk-test-fake"));
        assert!(reviewer.try_recv().unwrap().is_none());
        body["credential_confirmation"] = json!("wrong");
        assert_ne!(run(&body).0, 200);
        assert!(reviewer.try_recv().unwrap().is_none());
        let confirmation = challenge["confirmation"].as_str().unwrap();
        body["credential_confirmation"] = json!(confirmation);
        std::thread::scope(|scope| {
            let model = scope.spawn(|| {
                reviewer
                    .recv_timeout(TEST_WAIT)
                    .unwrap()
                    .unwrap()
                    .respond(Response::from_string("private detail").with_status_code(503))
                    .unwrap();
            });
            let (code, result) = run(&body);
            model.join().unwrap();
            assert_eq!(code, 200);
            assert!(
                result["message"].as_str().unwrap().contains("503"),
                "{result}"
            );
            assert!(!result.to_string().contains("private detail"));
        });
        let failed = events(&api.controller, &card)
            .into_iter()
            .find(|e| e.kind == "manual_review.finished")
            .unwrap();
        assert!(failed.detail.contains("503") && !failed.detail.contains("private detail"));
        let previous =
            serde_json::from_str::<Value>(&failed.detail).unwrap()["reviewer_session"].clone();
        assert_eq!(run(&body).0, 409);
        body["retry_session_id"] = json!("wrong-session");
        assert_eq!(run(&body).0, 409);
        body["retry_session_id"] = previous.clone();
        assert_eq!(run(&body).0, 409);
        body.as_object_mut()
            .unwrap()
            .remove("credential_confirmation");
        let (code, fresh) = run(&body);
        assert_eq!(code, 409);
        let token = fresh["credential_warning"]["confirmation"]
            .as_str()
            .unwrap();
        assert_ne!(token, confirmation);
        body["credential_confirmation"] = json!(token);
        assert!(reviewer.try_recv().unwrap().is_none());
        std::thread::scope(|scope| {
            let model =
                scope.spawn(|| respond(&reviewer, json!({"role":"assistant","content":APPROVE})));
            let (code, result) = run(&body);
            assert_eq!(code, 200, "{result}");
            let request = model.join().unwrap();
            let evidence: Value =
                serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
            assert_eq!(evidence["patch"]["text"], patch);
        });
        assert_eq!(run(&body).0, 409);
        assert!(reviewer.try_recv().unwrap().is_none());
        let audit = events(&api.controller, &card)
            .into_iter()
            .find(|e| e.kind == "manual_review.claimed" && e.detail.contains("retry_session_id"))
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&audit.detail).unwrap()["retry_session_id"],
            previous
        );
        assert!(!audit.detail.contains(token));
        assert!(!audit.detail.contains(confirmation));
        assert!(!audit.detail.contains("sk-test-fake"));
        assert_eq!(
            serde_json::from_str::<Value>(&audit.detail).unwrap()["credential_override_by"],
            "local-operator"
        );
    }

    #[test]
    fn manual_review_runs_the_configured_reviewer_and_never_fakes_autonomy() {
        let (c, _project, card, attempt, reviewer) = recovered_card(Policy::PatchOnly);
        let evidence = std::thread::scope(|scope| {
            let model =
                scope.spawn(|| respond(&reviewer, json!({"role":"assistant","content":APPROVE})));
            let result = c.run_review_now(&card, &attempt, REVISION, "patch_only");
            let request = model.join().unwrap();
            (result, request)
        });
        let (result, request) = evidence;
        let result = result.unwrap();
        assert_eq!(result["status"], "done", "{result}");
        assert_eq!(
            c.board.card(&card).unwrap().status,
            crate::board::CardStatus::Done
        );
        assert_eq!(request["model"], "review-fixture");
        assert!(request["tools"].is_null());
        let evidence: Value =
            serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(evidence["attempt_id"], attempt);
        assert_eq!(evidence["candidate_revision"], REVISION);
        // The body is the requirements fallback for the explicit operator run.
        assert_eq!(evidence["acceptance"], BODY);
        let events = events(&c, &card);
        assert!(events.iter().any(|e| e.kind == "manual_review.claimed"));
        let finished = events
            .iter()
            .find(|e| e.kind == "manual_review.finished")
            .unwrap();
        let receipt: Value = serde_json::from_str(&finished.detail).unwrap();
        assert_eq!(receipt["verdict"]["decision"], "approve");
        assert!(!events.iter().any(|e| e.kind == "auto_review.claimed"));
        assert!(!events.iter().any(|e| e.kind == "auto_review.finished"));
        assert!(!events
            .iter()
            .any(|e| e.kind == crate::dispatch::AUTONOMOUS_ATTEMPT_EVENT));
        // A duplicate run is refused, not replayed.
        let again = c.run_review_now(&card, &attempt, REVISION, "patch_only");
        assert!(again.is_err());
    }

    #[test]
    fn manual_review_with_auto_merge_and_no_destination_asks_for_follow_up() {
        let (c, _project, card, attempt, reviewer) = recovered_card(Policy::AutoMerge);
        let result = std::thread::scope(|scope| {
            let model =
                scope.spawn(|| respond(&reviewer, json!({"role":"assistant","content":APPROVE})));
            let result = c.run_review_now(&card, &attempt, REVISION, "auto_merge");
            model.join().unwrap();
            result
        })
        .unwrap();
        assert_eq!(result["status"], "needs_operator", "{result}");
        assert!(result["message"]
            .as_str()
            .unwrap()
            .contains("forge destination"));
        assert!(c.board.publication(&card).unwrap().is_none());
        assert_eq!(
            c.board.card(&card).unwrap().status,
            crate::board::CardStatus::Review
        );
    }

    #[test]
    fn manual_review_refuses_stale_attempt_revision_and_policy() {
        let (c, _project, card, attempt, reviewer) = recovered_card(Policy::PatchOnly);
        assert!(c
            .run_review_now(&card, "other-attempt", REVISION, "patch_only")
            .is_err());
        assert!(c
            .run_review_now(&card, &attempt, BASE, "patch_only")
            .is_err());
        assert!(c
            .run_review_now(&card, &attempt, REVISION, "auto_merge")
            .is_err());
        assert!(c
            .run_review_now(&card, &attempt, REVISION, "not-a-policy")
            .is_err());
        assert!(reviewer.try_recv().unwrap().is_none());
        std::thread::scope(|scope| {
            let model =
                scope.spawn(|| respond(&reviewer, json!({"role":"assistant","content":APPROVE})));
            c.run_review_now(&card, &attempt, REVISION, "patch_only")
                .unwrap();
            model.join().unwrap();
        });
        assert!(reviewer.try_recv().unwrap().is_none());
    }

    #[test]
    fn recovered_rework_queues_once_and_dispatches_without_auto_triage() {
        let (c, project, card, attempt, reviewer) = recovered_card(Policy::PatchOnly);
        let mut settings = c.board.project_settings(&project).unwrap();
        settings.auto_dispatch = true;
        c.board.set_project_settings(&project, &settings).unwrap();
        let verdict = json!({"decision":"request_changes","rationale":"Fix both operands.","findings":["First operand.","Second operand."]});
        std::thread::scope(|scope| {
            let model = scope.spawn(|| {
                respond(
                    &reviewer,
                    json!({"role":"assistant","content":verdict.to_string()}),
                )
            });
            let result = c
                .run_review_now(&card, &attempt, REVISION, "patch_only")
                .unwrap();
            model.join().unwrap();
            assert_eq!(result["status"], "rework_pending");
        });
        assert_eq!(
            c.board.card(&card).unwrap().status,
            crate::board::CardStatus::Ready
        );
        // Recreate the pre-upgrade state: terminal verdict but no Ready event.
        {
            let db = c.board.conn_for_events().unwrap();
            db.execute(
                "DELETE FROM events WHERE card_id=?1 AND kind='auto_review.rework_ready'",
                [&card],
            )
            .unwrap();
            db.execute("UPDATE cards SET status='review',payload=json_set(payload,'$.status','review') WHERE id=?1",[&card]).unwrap();
        }
        let admission = c.board.pending_auto_review_rework(&card).unwrap().unwrap();
        c.board.queue_pending_rework(&admission).unwrap();
        c.board.queue_pending_rework(&admission).unwrap();
        assert_eq!(
            events(&c, &card)
                .iter()
                .filter(|e| e.kind == "auto_review.rework_ready")
                .count(),
            1
        );
        let snapshot = c.board.preview_review_rework(&admission).unwrap().unwrap();
        assert_eq!(snapshot.rationale, "Fix both operands.");
        assert_eq!(snapshot.findings, ["First operand.", "Second operand."]);
        let session = c.sessions.get(&snapshot.reviewer_session).unwrap().unwrap();
        let binding = crate::board::run_binding::Pending {
            implementer: admission.implementer.clone(),
            reviewer: admission.reviewer.clone(),
            work_policy_stamp: admission.work_policy_stamp.clone(),
        };
        assert!(c
            .dispatcher
            .claim_review_rework(
                "attempt-next",
                &c.lifecycle,
                &admission,
                &snapshot,
                &session,
                &settings,
                &binding
            )
            .unwrap()
            .is_some());
        assert!(c.board.pending_auto_review_rework(&card).unwrap().is_none());
        // The dispatched rework worker fails: close its attempt with realistic
        // RunEvidence, which parks the card behind a transient block.
        let evidence = json!({
            "attempt_id": "attempt-next",
            "instructions": ["Swap the operands in the addition helper."],
            "error": "The worker stream broke before any edit.",
            "files_changed": "",
            "failed_checks": [["cargo test --locked --quiet", "exit status 101"]],
        });
        assert_eq!(
            c.board
                .finish_card_run(
                    "attempt-next",
                    &evidence.to_string(),
                    Some("The worker stream broke before any edit."),
                    None
                )
                .unwrap(),
            crate::board::CardStatus::Blocked
        );
        let outcome = events(&c, &card)
            .into_iter()
            .rev()
            .find(|e| e.kind == "attempt.run_outcome")
            .unwrap();
        let recorded: Value = serde_json::from_str(&outcome.detail).unwrap();
        assert_eq!(recorded["attempt_id"], "attempt-next");
        assert!(recorded["error"].is_string(), "{recorded}");
        assert!(events(&c, &card)
            .iter()
            .any(|e| e.kind == "attempt.released" && e.detail == "attempt-next"));
        // The failed attempt cannot be closed twice, and the block stops any
        // rework reservation while it is active.
        assert!(c
            .board
            .finish_card_run("attempt-next", &evidence.to_string(), Some("again"), None)
            .is_err());
        assert!(c
            .dispatcher
            .claim_review_rework(
                "attempt-blocked",
                &c.lifecycle,
                &admission,
                &snapshot,
                &session,
                &settings,
                &binding
            )
            .unwrap()
            .is_none());
        // The operator unblock restores the original pending intent.
        assert_eq!(
            c.board.unblock_card(&card).unwrap().status,
            crate::board::CardStatus::Ready
        );
        assert_eq!(
            c.board.pending_auto_review_rework(&card).unwrap().unwrap(),
            admission
        );
        // The fresh preview preserves the original review evidence.
        let fresh = c.board.preview_review_rework(&admission).unwrap().unwrap();
        assert_eq!(fresh.rationale, "Fix both operands.");
        assert_eq!(fresh.findings, ["First operand.", "Second operand."]);
        assert_eq!(fresh.candidate_revision, REVISION);
        // The stale prior snapshot cannot reserve a new attempt.
        assert!(c
            .dispatcher
            .claim_review_rework(
                "attempt-stale",
                &c.lifecycle,
                &admission,
                &snapshot,
                &session,
                &settings,
                &binding
            )
            .unwrap()
            .is_none());
        // The fresh snapshot reserves exactly one replacement attempt.
        let fresh_session = c.sessions.get(&fresh.reviewer_session).unwrap().unwrap();
        assert!(c
            .dispatcher
            .claim_review_rework(
                "attempt-fresh",
                &c.lifecycle,
                &admission,
                &fresh,
                &fresh_session,
                &settings,
                &binding
            )
            .unwrap()
            .is_some());
        assert!(c.board.pending_auto_review_rework(&card).unwrap().is_none());
        // A duplicate dispatch from the same snapshot is refused.
        assert!(c
            .dispatcher
            .claim_review_rework(
                "attempt-dup",
                &c.lifecycle,
                &admission,
                &fresh,
                &fresh_session,
                &settings,
                &binding
            )
            .unwrap()
            .is_none());
    }

    #[test]
    fn manual_review_never_replays_an_uncertain_request() {
        let (c, _project, card, attempt, reviewer) = recovered_card(Policy::PatchOnly);
        let result = std::thread::scope(|scope| {
            let model = scope.spawn(|| {
                let mut request = reviewer.recv_timeout(TEST_WAIT).unwrap().unwrap();
                request.respond(Response::empty(503)).unwrap();
            });
            let result = c.run_review_now(&card, &attempt, REVISION, "patch_only");
            model.join().unwrap();
            result
        })
        .unwrap();
        assert_eq!(result["status"], "needs_operator", "{result}");
        assert_eq!(
            c.board.card(&card).unwrap().status,
            crate::board::CardStatus::Review
        );
        assert!(reviewer.try_recv().unwrap().is_none());
        // The attempt is consumed: no second request, no retry.
        let again = c.run_review_now(&card, &attempt, REVISION, "patch_only");
        assert!(again.is_err());
    }
}
