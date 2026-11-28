//! M2.3 acceptance: restart before dispatch, after claim, and after an effect
//! with no reply. Unknown outcomes are reconciled before any retry.

use chrono::Utc;
use harness::attribution::Delta;
use harness::journal::{Check, Journal, RecoveryAction};

#[test]
fn three_crash_points_are_reconciled_without_duplicate_effects() {
    let path = Journal::scratch("m2-3");
    let base = "base-revision";
    let changed = "changed-revision";

    // Crash 1: controller restarted before dispatch.
    {
        let journal = Journal::open(&path).unwrap();
        let state = journal.recover("card-1").unwrap();
        assert_eq!(state.next_action, RecoveryAction::Dispatch);
        assert!(state.patch.is_empty() && state.checks.is_empty());
    }

    // Crash 2: intent recorded (claim made) but tool never replied.
    let first_intent = {
        let journal = Journal::open(&path).unwrap();
        journal
            .begin_intent("card-1", "attempt-1", "edit", "app.rs", base)
            .unwrap()
    };
    {
        let restarted = Journal::open(&path).unwrap();
        let unresolved = restarted.unresolved().unwrap();
        assert_eq!(unresolved.len(), 1);
        let action = restarted.reconcile(&unresolved[0], base, false).unwrap();
        assert_eq!(
            action,
            RecoveryAction::RetryUnknown(first_intent.id.clone())
        );
        assert!(restarted.unresolved().unwrap().is_empty());
    }

    // Crash 3: the tool took effect but its reply was never recorded.
    let second_intent = {
        let journal = Journal::open(&path).unwrap();
        journal
            .begin_intent("card-1", "attempt-2", "shell", "cargo test", base)
            .unwrap()
    };
    {
        let restarted = Journal::open(&path).unwrap();
        let unresolved = restarted.unresolved().unwrap();
        assert_eq!(unresolved.len(), 1);
        let action = restarted.reconcile(&unresolved[0], changed, true).unwrap();
        assert_eq!(
            action,
            RecoveryAction::ResumeObserved(second_intent.id.clone())
        );
        assert!(restarted.unresolved().unwrap().is_empty());
    }

    // A fresh controller must not retry the observed effect.
    {
        let restarted = Journal::open(&path).unwrap();
        assert!(restarted.unresolved().unwrap().is_empty());
        assert!(
            restarted.recover("card-1").unwrap().next_action
                != RecoveryAction::RetryUnknown(second_intent.id.clone())
        );
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn recovery_returns_patch_checks_unread_question_and_next_action() {
    let path = Journal::scratch("m2-3-recover");
    let delta = Delta {
        card_id: "card-2".to_string(),
        path: "app.rs".to_string(),
        owner: "A".to_string(),
        claim_generation: 0,
        base_revision: "base".to_string(),
        result_revision: "result".to_string(),
        after: "pub fn add() {}".to_string(),
        recorded_at: Utc::now(),
    };
    let check = Check {
        card_id: "card-2".to_string(),
        name: "cargo test".to_string(),
        passed: true,
        revision: "result".to_string(),
        recorded_at: Utc::now(),
    };
    {
        let journal = Journal::open(&path).unwrap();
        journal.record_delta(&delta).unwrap();
        journal.record_check(&check).unwrap();
        let question = journal.ask("card-2", "Which API shape?").unwrap();
        assert!(question.unread);

        let recovered = journal.recover("card-2").unwrap();
        assert_eq!(recovered.patch, vec![delta.clone()]);
        assert_eq!(recovered.checks, vec![check.clone()]);
        assert_eq!(recovered.unread_questions.len(), 1);
        assert_eq!(
            recovered.next_action,
            RecoveryAction::AwaitAnswer(question.id.clone())
        );

        journal
            .answer(&question.id, "Use the versioned contract")
            .unwrap();
        let after_answer = journal.recover("card-2").unwrap();
        assert!(after_answer.unread_questions.is_empty());
        assert_eq!(after_answer.next_action, RecoveryAction::AwaitReview);
    }
    std::fs::remove_file(&path).ok();
}
