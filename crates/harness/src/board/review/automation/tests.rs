use super::*;
use crate::board::review::{Candidate, Reviewer};
use crate::board::run_binding::Pending;
use crate::dispatch::Dispatcher;
use crate::policy::Policy;
use crate::sessions::SessionRegistry;
use crate::verifier::CandidatePatch;
use rusqlite::params;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

const BASE: &str = "0123456789abcdef0123456789abcdef01234567";
const REVISION: &str = "123456789abcdef0123456789abcdef012345678";
const APPROVE: &str = r#"{"decision":"approve","rationale":"The criterion is met.","findings":[]}"#;
const REWORK: &str = r#"{"decision":"request_changes","rationale":"The criterion failed.","findings":["example:1 remains incorrect."]}"#;

struct Fixture {
    dir: PathBuf,
    board: Arc<Board>,
    admission: Admission,
    sessions: SessionRegistry,
}

impl Fixture {
    fn new() -> Self {
        Self::with_policy(Policy::PatchOnly, true)
    }

    fn with_policy(policy: Policy, autonomous: bool) -> Self {
        Self::with_worker(policy, autonomous, autonomous)
    }

    fn with_worker(policy: Policy, autonomous: bool, bind_worker: bool) -> Self {
        let dir = crate::types::scratch_root().join(format!("auto-review-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let board = Arc::new(Board::open(&dir.join("board.db")).unwrap());
        let project = board.create_project("Review").unwrap();
        let card = board
            .create_triage_card(&project.id, "Example", "Use the new value.", 0)
            .unwrap();
        board
            .specify_card(
                &card.id,
                "Update example",
                "Edit it",
                "The new value is shown.",
            )
            .unwrap();
        let identity = |profile: &str, agent: &str| Identity {
            profile_id: profile.into(),
            agent_name: agent.into(),
            scope: AgentScope::Project(project.id.clone()),
            fingerprint: format!("pinned-{agent}"),
        };
        // Use persisted settings as a controller would, without involving the HTTP API.
        let settings = crate::sandbox::ProjectSettings {
            auto_review_profile: Some("review".into()),
            auto_review_binding: Some("pinned-reviewer".into()),
            ..Default::default()
        };
        board.set_project_settings(&project.id, &settings).unwrap();
        if policy != Policy::PatchOnly {
            board
                .update_project_configuration_and_policy(
                    &project.id,
                    Some(policy),
                    |_, _, _| Ok(()),
                )
                .unwrap();
            board
                .set_project_location(
                    &project.id,
                    "/unused",
                    Some("git@github.com:owner/repo.git"),
                    Some("main"),
                )
                .unwrap();
        }
        let work_policy_stamp = board.auto_review_policy_stamp(&project.id).unwrap();
        let mut admission = Admission {
            project_id: project.id.clone(),
            card_id: card.id,
            attempt_id: String::new(),
            candidate_revision: REVISION.into(),
            implementer_session: String::new(),
            implementer: identity(&card.owner_profile, "editor"),
            reviewer: identity("review", "reviewer"),
            work_policy_stamp,
            manual: false,
        };
        let sessions = SessionRegistry::open_in_memory().unwrap();
        verified_attempt(&board, &sessions, &mut admission, autonomous, bind_worker);
        Self {
            dir,
            board,
            admission,
            sessions,
        }
    }

    fn session(&self) -> Session {
        let admission = &self.admission;
        self.sessions
            .create_auto_review(
                &admission.reviewer.agent_name,
                &admission.project_id,
                "Review the candidate",
                &admission.reviewer.profile_id,
            )
            .unwrap()
    }

    fn claim(&self, session: &Session) -> Claim {
        self.board
            .claim_auto_review(&self.admission, session)
            .unwrap()
            .unwrap()
    }

    fn status(&self) -> CardStatus {
        self.board.card(&self.admission.card_id).unwrap().status
    }

    fn apply(&self, claim: Claim, session: &Session, response: &str) -> Projection {
        let session = self.complete_session(session);
        self.board
            .apply_auto_review(claim, &self.admission, &session, response)
            .unwrap()
    }

    fn complete_session(&self, session: &Session) -> Session {
        self.sessions
            .set_status(&session.id, SessionStatus::Completed)
            .unwrap();
        self.sessions.get(&session.id).unwrap().unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn verified_attempt(
    board: &Arc<Board>,
    sessions: &SessionRegistry,
    admission: &mut Admission,
    autonomous: bool,
    bind_worker: bool,
) {
    let project = &admission.project_id;
    let card = &admission.card_id;
    let attempt = Dispatcher::new(board.clone(), 1)
        .dispatch(project)
        .unwrap()
        .pop()
        .unwrap();
    if autonomous {
        // Exercise the durable Board write seam without running an implementation.
        let mut db = board.lock().unwrap();
        let tx = db.transaction().unwrap();
        Board::event(
            &tx,
            card,
            crate::dispatch::AUTONOMOUS_ATTEMPT_EVENT,
            &attempt.id,
        )
        .unwrap();
        Board::store_autonomous_run_binding_in(
            &tx,
            &attempt.id,
            project,
            card,
            &Pending {
                implementer: admission.implementer.clone(),
                reviewer: admission.reviewer.clone(),
                work_policy_stamp: admission.work_policy_stamp.clone(),
            },
            None,
        )
        .unwrap();
        tx.commit().unwrap();
    }
    let worker = sessions
        .create_card_profile(
            &admission.implementer.agent_name,
            &board.card(card).unwrap(),
        )
        .unwrap();
    if bind_worker {
        assert!(board
            .bind_autonomous_run_session(&attempt.id, &worker)
            .unwrap());
    }
    admission.implementer_session = worker.id;
    let patch = CandidatePatch {
        text: "diff --git a/example b/example\n--- a/example\n+++ b/example\n@@ -1 +1 @@\n-old\n+new\n".into(),
        truncated: false,
    };
    let checks = json!({
        "regression": "passed",
        "base": "failed",
        "candidate_revision": REVISION,
        "base_revision": BASE,
        "command": "cargo test --quiet",
    });
    assert_eq!(
        board
            .finish_card_run(
                &attempt.id,
                "{}",
                None,
                Some(Candidate {
                    patch: &patch,
                    revision: REVISION,
                    checks: &checks
                }),
            )
            .unwrap(),
        CardStatus::Review,
    );
    admission.attempt_id = attempt.id;
}

#[test]
fn caller_cannot_replace_or_invent_the_worker_binding() {
    let fixture = Fixture::with_worker(Policy::PatchOnly, true, false);
    assert!(fixture
        .board
        .auto_review_input(&fixture.admission)
        .unwrap()
        .is_none());
    assert!(fixture
        .board
        .claim_auto_review(&fixture.admission, &fixture.session())
        .unwrap()
        .is_none());

    let fixture = Fixture::new();
    let session = fixture.session();
    let original = fixture
        .board
        .autonomous_review_admission(&fixture.admission.card_id)
        .unwrap()
        .unwrap();
    assert_eq!(original, fixture.admission);
    let changes: [fn(&mut Admission); 4] = [
        |admission| admission.implementer_session = "other-worker-session".into(),
        |admission| admission.implementer.agent_name = "other-editor".into(),
        |admission| admission.implementer.fingerprint = "other-editor-binding".into(),
        |admission| admission.reviewer.scope = AgentScope::Global,
    ];
    for change in changes {
        let mut forged = original.clone();
        change(&mut forged);
        assert!(fixture.board.auto_review_input(&forged).unwrap().is_none());
        assert!(
            fixture
                .board
                .claim_auto_review(&forged, &session)
                .unwrap()
                .is_none(),
            "caller-supplied binding was accepted: {forged:?}"
        );
    }
    assert_eq!(fixture.status(), CardStatus::Review);
    let input = fixture.board.auto_review_input(&original).unwrap().unwrap();
    let claim = fixture
        .board
        .claim_auto_review(&original, &session)
        .unwrap()
        .unwrap();
    assert_eq!(claim.input().user_message(), input.user_message());
    assert!(claim.matches_admission_session(&original, &session));
    assert!(!claim.matches_admission_session(&original, &fixture.session()));
    let mut current = original.clone();
    current.implementer_session = "other-worker-session".into();
    assert!(!claim.matches_admission_session(&current, &session));
    assert_eq!(
        fixture
            .board
            .apply_auto_review(
                claim,
                &current,
                &fixture.complete_session(&session),
                APPROVE
            )
            .unwrap(),
        Projection::Stale,
    );
    assert_eq!(fixture.status(), CardStatus::Review);
}

#[test]
fn verdict_does_not_apply_when_worker_binding_is_lost_after_claim() {
    let fixture = Fixture::new();
    let session = fixture.session();
    let claim = fixture.claim(&session);
    assert!(fixture.board.auto_review_claim_is_current(&claim).unwrap());
    // Model a lost durable worker record. The original in-memory admission
    // and reviewer session still match, but cannot authorize projection.
    fixture
        .board
        .lock()
        .unwrap()
        .execute(
            "DELETE FROM autonomous_run_bindings WHERE attempt_id=?1",
            [&fixture.admission.attempt_id],
        )
        .unwrap();
    assert!(!fixture.board.auto_review_claim_is_current(&claim).unwrap());
    assert_eq!(fixture.apply(claim, &session, APPROVE), Projection::Stale);
    assert_eq!(fixture.status(), CardStatus::Review);
    assert!(fixture
        .board
        .publication(&fixture.admission.card_id)
        .unwrap()
        .is_none());
}

#[test]
fn manual_work_and_agent_aliases_are_not_admitted() {
    let fixture = Fixture::with_policy(Policy::PatchOnly, false);
    assert!(fixture
        .board
        .claim_auto_review(&fixture.admission, &fixture.session())
        .unwrap()
        .is_none());
    let fixture = Fixture::new();
    let mut alias = fixture.admission.clone();
    alias
        .implementer
        .agent_name
        .clone_from(&alias.reviewer.agent_name);
    assert!(fixture
        .board
        .claim_auto_review(&alias, &fixture.session())
        .unwrap()
        .is_none());
}

#[test]
fn manual_approval_and_settings_generation_win_before_the_verdict() {
    let fixture = Fixture::new();
    let session = fixture.session();
    let claim = fixture.claim(&session);
    fixture
        .board
        .approve_review(
            &fixture.admission.card_id,
            "Manual approval",
            Some(&fixture.admission.attempt_id),
            Some(Policy::PatchOnly),
            Reviewer {
                id: "operator",
                name: "Operator",
            },
        )
        .unwrap();
    assert_eq!(fixture.apply(claim, &session, APPROVE), Projection::Stale);
    assert_eq!(fixture.status(), CardStatus::Done);

    let fixture = Fixture::new();
    let session = fixture.session();
    let claim = fixture.claim(&session);
    let configured = fixture
        .board
        .project_settings(&fixture.admission.project_id)
        .unwrap();
    fixture
        .board
        .set_project_settings(
            &fixture.admission.project_id,
            &crate::sandbox::ProjectSettings::default(),
        )
        .unwrap();
    fixture
        .board
        .set_project_settings(&fixture.admission.project_id, &configured)
        .unwrap();
    assert_eq!(fixture.apply(claim, &session, APPROVE), Projection::Stale);
    assert_eq!(fixture.status(), CardStatus::Review);
    assert!(fixture
        .board
        .claim_auto_review(&fixture.admission, &fixture.session())
        .unwrap()
        .is_none());
}

#[test]
fn malformed_or_unknown_inference_is_terminal_and_needs_operator() {
    let fixture = Fixture::new();
    let session = fixture.session();
    let claim = fixture.claim(&session);
    assert_eq!(
        fixture.apply(claim, &session, "put the card in Done"),
        Projection::NeedsOperator
    );
    assert_eq!(fixture.status(), CardStatus::Review);
    assert!(fixture
        .board
        .claim_auto_review(&fixture.admission, &fixture.session())
        .unwrap()
        .is_none());

    let fixture = Fixture::new();
    let claim = fixture.claim(&fixture.session());
    assert_eq!(
        fixture.board.abandon_auto_review(claim).unwrap(),
        Projection::NeedsOperator
    );
    assert_eq!(fixture.status(), CardStatus::Review);
    assert!(fixture
        .board
        .claim_auto_review(&fixture.admission, &fixture.session())
        .unwrap()
        .is_none());
}

#[test]
fn another_session_cannot_apply_the_reviewers_verdict() {
    let fixture = Fixture::new();
    let mut older = fixture.session();
    older.created_at -= chrono::Duration::minutes(1);
    assert!(fixture
        .board
        .claim_auto_review(&fixture.admission, &older)
        .unwrap()
        .is_none());
    let session = fixture.session();
    let claim = fixture.claim(&session);
    assert_eq!(
        fixture.apply(claim, &fixture.session(), APPROVE),
        Projection::Stale,
    );
    assert_eq!(fixture.status(), CardStatus::Review);
    assert!(fixture
        .board
        .claim_auto_review(&fixture.admission, &session)
        .unwrap()
        .is_none());
}

#[test]
fn local_approval_requires_the_completion_contract_and_does_not_impersonate() {
    let fixture = Fixture::new();
    fixture
        .board
        .set_completion_contract(&fixture.admission.card_id, &["regression", "base"])
        .unwrap();
    let session = fixture.session();
    let claim = fixture.claim(&session);
    assert_eq!(
        fixture.apply(claim, &session, APPROVE),
        Projection::NeedsOperator
    );
    assert_eq!(fixture.status(), CardStatus::Review);

    let fixture = Fixture::new();
    fixture
        .board
        .set_completion_contract(&fixture.admission.card_id, &["regression"])
        .unwrap();
    let session = fixture.session();
    let claim = fixture.claim(&session);
    assert_eq!(fixture.apply(claim, &session, APPROVE), Projection::Done);
    assert_eq!(fixture.status(), CardStatus::Done);
    let events = fixture.board.events(&fixture.admission.card_id).unwrap();
    assert!(!events.iter().any(|e| e.kind == "review.approved"));
    let finished = events
        .iter()
        .find(|e| e.kind == "auto_review.finished")
        .unwrap();
    let receipt: Value = decode(&finished.detail).unwrap();
    assert_eq!(receipt["reviewer_session"], session.id);
    assert_eq!(receipt["verdict"]["decision"], "approve");
    assert!(fixture
        .board
        .publication(&fixture.admission.card_id)
        .unwrap()
        .is_none());
}

#[test]
fn approved_forge_candidate_waits_for_the_existing_publisher() {
    let fixture = Fixture::with_policy(Policy::HumanApproval, true);
    fixture
        .board
        .set_completion_contract(&fixture.admission.card_id, &["regression", "forge-check"])
        .unwrap();
    let session = fixture.session();
    let claim = fixture.claim(&session);
    assert_eq!(
        fixture.apply(claim, &session, APPROVE),
        Projection::PublicationRequested
    );
    assert_eq!(fixture.status(), CardStatus::Review);
    let publication = fixture
        .board
        .publication(&fixture.admission.card_id)
        .unwrap()
        .unwrap();
    assert_eq!(publication.attempt, fixture.admission.attempt_id);
    assert_eq!(publication.candidate_revision, REVISION);
    assert!(matches!(
        fixture
            .board
            .check_publication_contract(&fixture.admission.card_id, &publication),
        Err(BoardError::MissingCompletionChecks(_)),
    ));
}

#[test]
fn changes_return_to_ready_with_feedback_before_a_new_attempt() {
    let mut fixture = Fixture::new();
    for index in 0..3 {
        let session = fixture.session();
        let claim = fixture.claim(&session);
        assert_eq!(
            fixture.apply(claim, &session, REWORK),
            if index == 2 {
                Projection::NeedsOperator
            } else {
                Projection::ReworkPending
            }
        );
        assert_eq!(
            fixture.status(),
            if index == 2 {
                CardStatus::Review
            } else {
                CardStatus::Ready
            }
        );
        let reopened = Board::open(&fixture.dir.join("board.db")).unwrap();
        assert_eq!(
            reopened.attempts(&fixture.admission.card_id).unwrap().len(),
            index + 1
        );
        let pending = reopened
            .pending_auto_review_rework(&fixture.admission.card_id)
            .unwrap();
        if index == 2 {
            assert_eq!(pending, None);
        } else {
            assert_eq!(pending.as_ref(), Some(&fixture.admission));
            let events = reopened.events(&fixture.admission.card_id).unwrap();
            let event = events
                .iter()
                .rev()
                .find(|e| e.kind == "auto_review.rework_ready")
                .unwrap();
            let detail: Value = decode(&event.detail).unwrap();
            assert_eq!(detail["attempt_id"], fixture.admission.attempt_id);
            let feedback = detail["feedback"].as_str().unwrap();
            assert!(
                feedback.contains("The criterion failed.")
                    && feedback.contains("example:1 remains incorrect.")
            );
            verified_attempt(
                &fixture.board,
                &fixture.sessions,
                &mut fixture.admission,
                true,
                true,
            );
        }
    }
}

#[test]
fn unblocked_rework_reuses_original_binding_but_not_changed_evidence() {
    let f = Fixture::new();
    let a = &f.admission;
    let reviewer = f.session();
    assert_eq!(
        f.apply(f.claim(&reviewer), &reviewer, REWORK),
        Projection::ReworkPending
    );
    let snapshot = f.board.preview_review_rework(a).unwrap().unwrap();
    let completed = f.sessions.get(&reviewer.id).unwrap().unwrap();
    {
        let db = f.board.lock().unwrap();
        assert!(
            super::super::rework::consume_in(&db, a, &snapshot, &completed, "failed-worker")
                .unwrap()
        );
    }
    let lifecycle = crate::lifecycle::Lifecycle::open(&f.dir.join("retry.db")).unwrap();
    Dispatcher::new(f.board.clone(), 1)
        .claim(&a.project_id, &a.card_id, "failed-worker", &lifecycle)
        .unwrap()
        .unwrap();
    f.board
        .finish_card_run(
            "failed-worker",
            r#"{"attempt_id":"failed-worker","error":"verification failed"}"#,
            Some("verification failed"),
            None,
        )
        .unwrap();
    assert!(f
        .board
        .pending_auto_review_rework(&a.card_id)
        .unwrap()
        .is_none());
    f.board.unblock_card(&a.card_id).unwrap();
    assert_eq!(
        f.board
            .pending_auto_review_rework(&a.card_id)
            .unwrap()
            .as_ref(),
        Some(a)
    );
    assert_eq!(
        f.board
            .autonomous_review_admission(&a.card_id)
            .unwrap()
            .as_ref(),
        Some(a)
    );
    f.board
        .set_completion_contract(&a.card_id, &["additional-check"])
        .unwrap();
    assert!(f.board.preview_review_rework(a).unwrap().is_none());
}

#[test]
fn a_verified_attempt_can_start_only_one_reviewer_even_after_reopen() {
    let fixture = Fixture::new();
    assert!(fixture
        .board
        .auto_review_input(&fixture.admission)
        .unwrap()
        .is_some());
    let session = fixture.session();
    let mut stale = fixture.admission.clone();
    stale.candidate_revision = BASE.into();
    assert!(fixture
        .board
        .claim_auto_review(&stale, &session)
        .unwrap()
        .is_none());
    let claim = fixture
        .board
        .claim_auto_review(&fixture.admission, &session)
        .unwrap()
        .unwrap();
    assert!(claim
        .input()
        .user_message()
        .contains("The new value is shown."));
    drop(claim);

    // Simulate a lost inference result: no reply is available after restart.
    let reopened = Board::open(&fixture.dir.join("board.db")).unwrap();
    assert!(reopened
        .auto_review_input(&fixture.admission)
        .unwrap()
        .is_none());
    assert!(reopened
        .claim_auto_review(&fixture.admission, &fixture.session())
        .unwrap()
        .is_none());
    assert_eq!(
        reopened.card(&fixture.admission.card_id).unwrap().status,
        CardStatus::Review
    );
    assert_eq!(
        reopened
            .events(&fixture.admission.card_id)
            .unwrap()
            .iter()
            .filter(|e| e.kind == "auto_review.claimed")
            .count(),
        1,
    );
}

#[test]
fn only_sensitive_stops_allow_explicit_review_without_replaying_a_claim() {
    for reason in [
        StopReason::SensitiveEvidence,
        StopReason::ReviewerUnavailable,
    ] {
        let f = Fixture::new();
        assert!(f.board.stop_auto_review(&f.admission, reason).unwrap());
        let mut manual = f.admission.clone();
        manual.manual = true;
        manual.implementer_session.clear();
        let allowed = reason == StopReason::SensitiveEvidence;
        assert_eq!(
            matches!(
                f.board.manual_review_preflight(&manual).unwrap(),
                ManualPreflight::Ready(_)
            ),
            allowed
        );
        assert!(f
            .board
            .claim_auto_review(&f.admission, &f.session())
            .unwrap()
            .is_none());
        assert_eq!(
            f.board
                .claim_auto_review(&manual, &f.session())
                .unwrap()
                .is_some(),
            allowed
        );
        assert!(f
            .board
            .claim_auto_review(&manual, &f.session())
            .unwrap()
            .is_none());
    }
}

#[test]
fn stop_without_session_is_durable_and_preserves_human_review() {
    let fixture = Fixture::new();
    let admission = &fixture.admission;
    assert!(matches!(
        fixture.board.preflight_auto_review(admission).unwrap(),
        Preflight::Ready(_),
    ));
    assert!(!fixture
        .board
        .stop_auto_review(admission, StopReason::IncompleteEvidence)
        .unwrap());
    assert!(fixture
        .board
        .stop_auto_review(admission, StopReason::ReviewerUnavailable)
        .unwrap());
    let reopened = Board::open(&fixture.dir.join("board.db")).unwrap();
    assert!(matches!(
        reopened.preflight_auto_review(admission).unwrap(),
        Preflight::AlreadyRecorded,
    ));
    assert!(!reopened
        .stop_auto_review(admission, StopReason::SensitiveEvidence)
        .unwrap());
    assert!(reopened
        .claim_auto_review(admission, &fixture.session())
        .unwrap()
        .is_none());
    let events = reopened.events(&admission.card_id).unwrap();
    let stopped: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "auto_review.stopped")
        .collect();
    assert_eq!(stopped.len(), 1);
    let detail: Value = decode(&stopped[0].detail).unwrap();
    assert_eq!(detail["attempt_id"], admission.attempt_id);
    assert_eq!(detail["candidate_revision"], admission.candidate_revision);
    assert_eq!(detail["reviewer_profile"], admission.reviewer.profile_id);
    assert_eq!(detail["result"], "needs_operator");
    assert_eq!(detail["reason_code"], "reviewer_unavailable");
    assert!(detail.get("reviewer_session").is_none());
    assert!(detail.get("verdict").is_none());
    assert!(!events.iter().any(|e| e.kind == "auto_review.claimed"));
    assert_eq!(fixture.status(), CardStatus::Review);
    assert!(reopened.publication(&admission.card_id).unwrap().is_none());
    reopened
        .approve_review(
            &admission.card_id,
            "Reviewed manually",
            Some(&admission.attempt_id),
            Some(Policy::PatchOnly),
            Reviewer {
                id: "operator",
                name: "Operator",
            },
        )
        .unwrap();
    assert_eq!(fixture.status(), CardStatus::Done);
}

#[test]
fn only_current_sealed_evidence_can_be_stopped() {
    let fixture = Fixture::new();
    let admission = &fixture.admission;
    let mut stale = admission.clone();
    stale.candidate_revision = BASE.into();
    assert!(matches!(
        fixture.board.preflight_auto_review(&stale).unwrap(),
        Preflight::Ineligible
    ));
    assert!(!fixture
        .board
        .stop_auto_review(&stale, StopReason::ReviewerUnavailable)
        .unwrap());
    let board = &fixture.board;
    let settings = board.project_settings(&admission.project_id).unwrap();
    board
        .set_project_settings(
            &admission.project_id,
            &crate::sandbox::ProjectSettings::default(),
        )
        .unwrap();
    assert!(!board
        .stop_auto_review(admission, StopReason::ReviewerUnavailable)
        .unwrap());
    board
        .set_project_settings(&admission.project_id, &settings)
        .unwrap();
    assert!(!board
        .stop_auto_review(admission, StopReason::ReviewerUnavailable)
        .unwrap());

    let fixture = Fixture::new();
    let admission = &fixture.admission;
    // Preserve the sealed passing revision but remove its acceptance evidence.
    fixture
        .board
        .lock()
        .unwrap()
        .execute(
            "DELETE FROM card_specs WHERE card_id=?1",
            [&admission.card_id],
        )
        .unwrap();
    assert_eq!(
        fixture
            .board
            .autonomous_review_admission(&admission.card_id)
            .unwrap()
            .as_ref(),
        Some(admission)
    );
    assert!(matches!(
        fixture.board.preflight_auto_review(admission).unwrap(),
        Preflight::NeedsOperator(StopReason::IncompleteEvidence),
    ));
    assert!(!fixture
        .board
        .stop_auto_review(admission, StopReason::ReviewerUnavailable)
        .unwrap());
    assert!(fixture
        .board
        .stop_auto_review(admission, StopReason::IncompleteEvidence)
        .unwrap());
    assert_eq!(fixture.status(), CardStatus::Review);
}

#[test]
fn a_claim_or_human_decision_wins_a_late_stop() {
    let fixture = Fixture::new();
    let session = fixture.session();
    let claim = fixture.claim(&session);
    assert!(!fixture
        .board
        .stop_auto_review(&fixture.admission, StopReason::ReviewerUnavailable)
        .unwrap());
    assert_eq!(fixture.apply(claim, &session, APPROVE), Projection::Done);

    let fixture = Fixture::new();
    let admission = &fixture.admission;
    fixture
        .board
        .request_review_changes(
            &admission.card_id,
            "Rework manually",
            Some(&admission.attempt_id),
            Reviewer {
                id: "operator",
                name: "Operator",
            },
            false,
        )
        .unwrap();
    assert!(!fixture
        .board
        .stop_auto_review(admission, StopReason::SensitiveEvidence)
        .unwrap());
    assert!(!fixture
        .board
        .events(&admission.card_id)
        .unwrap()
        .iter()
        .any(|e| e.kind == "auto_review.stopped"));
}

#[test]
fn only_dedicated_completed_reviewer_sessions_can_sign_off() {
    let fixture = Fixture::new();
    let admission = &fixture.admission;
    let chat = fixture
        .sessions
        .create_profile(
            &admission.reviewer.agent_name,
            &admission.project_id,
            "Ordinary chat",
            &admission.reviewer.profile_id,
        )
        .unwrap();
    assert!(fixture
        .board
        .claim_auto_review(admission, &chat)
        .unwrap()
        .is_none());

    let running = fixture.session();
    let claim = fixture.claim(&running);
    assert!(claim.matches_admission_session(admission, &running));
    assert_eq!(
        fixture
            .board
            .apply_auto_review(claim, admission, &running, APPROVE)
            .unwrap(),
        Projection::Stale,
    );
    assert_eq!(fixture.status(), CardStatus::Review);
}

/// A recovered, non-autonomous candidate: no binding, no autonomous event.
fn manual_fixture(policy: Policy) -> (Fixture, Admission) {
    let fixture = Fixture::with_worker(policy, false, false);
    let mut admission = fixture.admission.clone();
    admission.manual = true;
    admission.implementer_session = String::new();
    (fixture, admission)
}

#[test]
fn manual_review_admits_a_recovered_candidate_without_a_binding() {
    let (fixture, admission) = manual_fixture(Policy::PatchOnly);
    assert!(matches!(
        fixture.board.manual_review_preflight(&admission).unwrap(),
        ManualPreflight::Ready(_),
    ));
    let session = fixture.session();
    let claim = fixture
        .board
        .claim_auto_review(&admission, &session)
        .unwrap()
        .unwrap();
    assert!(fixture
        .board
        .manual_review_candidate_current(&admission)
        .unwrap());
    let completed = fixture.complete_session(&session);
    let (projection, _) = fixture
        .board
        .apply_review(
            claim,
            &admission,
            &completed,
            APPROVE,
            Some(Policy::PatchOnly),
        )
        .unwrap();
    assert_eq!(projection, Projection::Done);
    assert_eq!(fixture.status(), CardStatus::Done);
    let events = fixture.board.events(&admission.card_id).unwrap();
    assert!(events.iter().any(|e| e.kind == "manual_review.claimed"));
    let finished = events
        .iter()
        .find(|e| e.kind == "manual_review.finished")
        .unwrap();
    let receipt: Value = decode(&finished.detail).unwrap();
    assert_eq!(receipt["verdict"]["decision"], "approve");
    assert_eq!(receipt["reviewer_session"], session.id);
    assert!(!events.iter().any(|e| e.kind == "auto_review.claimed"));
    assert!(!events
        .iter()
        .any(|e| e.kind == crate::dispatch::AUTONOMOUS_ATTEMPT_EVENT));
    assert!(!events.iter().any(|e| e.kind == "auto_review.finished"));
}

#[test]
fn manual_review_accepts_the_body_fallback_and_only_the_locked_command() {
    let (fixture, admission) = manual_fixture(Policy::PatchOnly);
    // The recovered shape: no saved spec acceptance, the body carries it.
    fixture
        .board
        .lock()
        .unwrap()
        .execute(
            "DELETE FROM card_specs WHERE card_id=?1",
            [&admission.card_id],
        )
        .unwrap();
    assert!(matches!(
        fixture.board.manual_review_preflight(&admission).unwrap(),
        ManualPreflight::Ready(_),
    ));
    // The automatic path keeps requiring the saved spec acceptance.
    assert!(fixture
        .board
        .auto_review_input(&fixture.admission)
        .unwrap()
        .is_none());

    let set_command = |command: &str| {
        fixture
            .board
            .lock()
            .unwrap()
            .execute(
                "UPDATE review_candidates SET checks=?1 WHERE attempt_id=?2",
                params![
                    json!({
                        "regression": "passed",
                        "base": "failed",
                        "candidate_revision": REVISION,
                        "base_revision": BASE,
                        "command": command,
                    })
                    .to_string(),
                    admission.attempt_id
                ],
            )
            .unwrap();
    };
    set_command("cargo test --locked --quiet");
    assert!(matches!(
        fixture.board.manual_review_preflight(&admission).unwrap(),
        ManualPreflight::Ready(_),
    ));
    let mut settings = fixture
        .board
        .project_settings(&admission.project_id)
        .unwrap();
    settings.verification_command = Some("cargo test --all-features".into());
    fixture
        .board
        .set_project_settings(&admission.project_id, &settings)
        .unwrap();
    let mut admission = admission.clone();
    admission.work_policy_stamp = fixture
        .board
        .auto_review_policy_stamp(&admission.project_id)
        .unwrap();
    assert!(matches!(
        fixture.board.manual_review_preflight(&admission).unwrap(),
        ManualPreflight::Blocked(ManualGate::Ineligible),
    ));
    set_command("cargo test");
    assert!(matches!(
        fixture.board.manual_review_preflight(&admission).unwrap(),
        ManualPreflight::Blocked(ManualGate::Ineligible),
    ));
    // The automatic validation never accepts the locked variant here.
    assert!(fixture
        .board
        .auto_review_input(&fixture.admission)
        .unwrap()
        .is_none());
}

#[test]
fn manual_review_claims_are_one_shot_and_revision_fenced() {
    let (fixture, admission) = manual_fixture(Policy::PatchOnly);
    let mut stale = admission.clone();
    stale.candidate_revision = BASE.into();
    assert!(fixture
        .board
        .claim_auto_review(&stale, &fixture.session())
        .unwrap()
        .is_none());
    let mut forged = admission.clone();
    forged.candidate_revision = REVISION.into();
    forged.attempt_id = "other-attempt".into();
    assert!(fixture
        .board
        .claim_auto_review(&forged, &fixture.session())
        .unwrap()
        .is_none());
    let session = fixture.session();
    assert!(fixture
        .board
        .claim_auto_review(&admission, &session)
        .unwrap()
        .is_some());
    // One claim per attempt: a second reviewer cannot join.
    assert!(fixture
        .board
        .claim_auto_review(&admission, &fixture.session())
        .unwrap()
        .is_none());
    assert_eq!(fixture.status(), CardStatus::Review);
}

#[test]
fn retry_replaces_only_the_named_terminal_failure_once() {
    let (fixture, admission) = manual_fixture(Policy::PatchOnly);
    let board = &fixture.board;
    let first = fixture.session();
    let claim = board
        .claim_auto_review(&admission, &first)
        .unwrap()
        .unwrap();
    let retry = || {
        board
            .claim_review(
                &admission,
                &fixture.session(),
                None,
                Some((&first.id, "operator")),
            )
            .unwrap()
    };
    assert!(retry().is_none());
    assert_eq!(
        board.abandon_auto_review(claim).unwrap(),
        Projection::NeedsOperator
    );
    let second = retry().unwrap();
    assert!(retry().is_none());
    assert!(board.auto_review_claim_is_current(&second).unwrap());
    board.abandon_auto_review(second).unwrap();
    assert!(retry().is_none());
    assert!(board
        .claim_auto_review(&admission, &fixture.session())
        .unwrap()
        .is_none());
}

#[test]
fn manual_review_fences_the_publication_policy() {
    let (fixture, admission) = manual_fixture(Policy::PatchOnly);
    let session = fixture.session();
    let claim = fixture
        .board
        .claim_auto_review(&admission, &session)
        .unwrap()
        .unwrap();
    let completed = fixture.complete_session(&session);
    let (projection, reason) = fixture
        .board
        .apply_review(
            claim,
            &admission,
            &completed,
            REWORK,
            Some(Policy::AutoMerge),
        )
        .unwrap();
    assert_eq!(projection, Projection::Stale);
    assert!(reason.contains("publication policy"));
    assert_eq!(fixture.status(), CardStatus::Review);
    assert!(fixture
        .board
        .publication(&admission.card_id)
        .unwrap()
        .is_none());
    // The stale policy record is terminal for this attempt.
    assert!(fixture
        .board
        .claim_auto_review(&admission, &fixture.session())
        .unwrap()
        .is_none());
}

#[test]
fn manual_review_bounds_the_pending_rework_intents() {
    let (mut fixture, mut admission) = manual_fixture(Policy::PatchOnly);
    for index in 0..3 {
        let session = fixture.session();
        let claim = fixture
            .board
            .claim_auto_review(&admission, &session)
            .unwrap()
            .unwrap();
        let completed = fixture.complete_session(&session);
        let (projection, _) = fixture
            .board
            .apply_review(
                claim,
                &admission,
                &completed,
                REWORK,
                Some(Policy::PatchOnly),
            )
            .unwrap();
        assert_eq!(
            projection,
            if index == 2 {
                Projection::NeedsOperator
            } else {
                Projection::ReworkPending
            }
        );
        assert_eq!(
            fixture.status(),
            if index == 2 {
                CardStatus::Review
            } else {
                CardStatus::Ready
            }
        );
        if index == 2 {
            assert!(fixture
                .board
                .pending_auto_review_rework(&admission.card_id)
                .unwrap()
                .is_none());
            break;
        }
        // The pending intent is visible to the existing rework consumer while
        // this attempt is still current.
        assert_eq!(
            fixture
                .board
                .pending_auto_review_rework(&admission.card_id)
                .unwrap()
                .as_ref(),
            Some(&admission)
        );
        verified_attempt(
            &fixture.board,
            &fixture.sessions,
            &mut fixture.admission,
            false,
            false,
        );
        // The next candidate needs the fresh attempt id in the manual admission.
        admission = fixture.admission.clone();
        admission.manual = true;
        admission.implementer_session = String::new();
    }
}

#[test]
fn a_stopped_rework_blocks_the_card_until_unblock_and_is_not_counted() {
    let mut f = Fixture::new();
    let a = f.admission.clone();
    let reviewer = f.session();
    assert_eq!(
        f.apply(f.claim(&reviewer), &reviewer, REWORK),
        Projection::ReworkPending
    );
    for _ in 0..2 {
        let snapshot = f.board.preview_review_rework(&a).unwrap().unwrap();
        f.board
            .stop_review_rework(&a, &snapshot, "The checkout is unavailable.")
            .unwrap();
        assert_eq!(f.status(), CardStatus::Blocked);
        let block = f.board.blocks(&a.card_id).unwrap().pop().unwrap();
        assert!(
            block.reason.starts_with("The checkout is unavailable.")
                && block.reason.contains("Unblock this card"),
            "{block:?}"
        );
        assert!(f.board.preview_review_rework(&a).unwrap().is_none());
        assert!(f
            .board
            .pending_auto_review_rework(&a.card_id)
            .unwrap()
            .is_none());
        f.board.unblock_card(&a.card_id).unwrap();
        assert_eq!(f.status(), CardStatus::Ready);
        assert_eq!(
            f.board
                .pending_auto_review_rework(&a.card_id)
                .unwrap()
                .as_ref(),
            Some(&a)
        );
    }
    // The operator takes another path. The rework that never ran is free.
    let snapshot = f.board.preview_review_rework(&a).unwrap().unwrap();
    f.board
        .stop_review_rework(&a, &snapshot, "The checkout is unavailable.")
        .unwrap();
    f.board.unblock_card(&a.card_id).unwrap();
    for expected in [
        Projection::ReworkPending,
        Projection::ReworkPending,
        Projection::NeedsOperator,
    ] {
        verified_attempt(&f.board, &f.sessions, &mut f.admission, true, true);
        let reviewer = f.session();
        let claim = f.claim(&reviewer);
        assert_eq!(f.apply(claim, &reviewer, REWORK), expected);
    }
}

#[test]
fn a_stop_after_a_failed_rework_keeps_the_retry() {
    let f = Fixture::new();
    let a = &f.admission;
    let reviewer = f.session();
    assert_eq!(
        f.apply(f.claim(&reviewer), &reviewer, REWORK),
        Projection::ReworkPending
    );
    let snapshot = f.board.preview_review_rework(a).unwrap().unwrap();
    let completed = f.sessions.get(&reviewer.id).unwrap().unwrap();
    {
        let db = f.board.lock().unwrap();
        assert!(
            super::super::rework::consume_in(&db, a, &snapshot, &completed, "failed-worker")
                .unwrap()
        );
    }
    let lifecycle = crate::lifecycle::Lifecycle::open(&f.dir.join("retry.db")).unwrap();
    Dispatcher::new(f.board.clone(), 1)
        .claim(&a.project_id, &a.card_id, "failed-worker", &lifecycle)
        .unwrap()
        .unwrap();
    f.board
        .finish_card_run(
            "failed-worker",
            r#"{"attempt_id":"failed-worker","error":"verification failed"}"#,
            Some("verification failed"),
            None,
        )
        .unwrap();
    f.board.unblock_card(&a.card_id).unwrap();
    for _ in 0..2 {
        let snapshot = f.board.preview_review_rework(a).unwrap().unwrap();
        f.board
            .stop_review_rework(a, &snapshot, "The checkout is unavailable.")
            .unwrap();
        f.board.unblock_card(&a.card_id).unwrap();
        assert_eq!(
            f.board
                .pending_auto_review_rework(&a.card_id)
                .unwrap()
                .as_ref(),
            Some(a)
        );
    }
}

#[test]
fn operator_text_cannot_pass_as_a_controller_rework_stop() {
    let f = Fixture::new();
    let a = &f.admission;
    let reviewer = f.session();
    let claim = f.claim(&reviewer);
    f.board
        .block_card(
            &a.card_id,
            crate::board::BlockKind::Capability,
            "Wait. Unblock this card to make the rework eligible again.",
        )
        .unwrap();
    f.board.unblock_card(&a.card_id).unwrap();
    assert_eq!(f.apply(claim, &reviewer, APPROVE), Projection::Stale);
}

#[test]
fn a_stop_recorded_without_its_block_stays_settled() {
    let f = Fixture::new();
    let a = &f.admission;
    let reviewer = f.session();
    assert_eq!(
        f.apply(f.claim(&reviewer), &reviewer, REWORK),
        Projection::ReworkPending
    );
    f.board
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO auto_review_rework_stopped VALUES (?1)",
            [&a.attempt_id],
        )
        .unwrap();
    f.board
        .block_card(&a.card_id, crate::board::BlockKind::Capability, "Wait.")
        .unwrap();
    f.board.unblock_card(&a.card_id).unwrap();
    assert!(f.board.preview_review_rework(a).unwrap().is_none());
}
