use super::{
    publication::{reported_approval, review_gate, review_outcome},
    *,
};

const PR: u64 = 7;
const HEAD: &str = "verified-head";
const MERGE: &str = "merge-commit";
const LOG: &str = "test failed with exit 1";
const MAINTAINER: &str =
    "Waiting for a maintainer to merge on GitLab (Entropy can't confirm which revision was approved)";

fn check(state: CheckState) -> Check {
    Check {
        name: "test".into(),
        status: state,
        url: Some("https://forge.example/check/7".into()),
        started_at: None,
        finished_at: None,
    }
}

fn status(state: ChangeState, checks: Vec<Check>) -> ChangeStatus {
    ChangeStatus {
        state,
        mergeable: None,
        head_sha: HEAD.into(),
        overall: ChangeStatus::overall(&checks),
        checks,
        review_decision: None,
        merge_commit: (state == ChangeState::Merged).then(|| MERGE.into()),
    }
}

fn assert_card_changes(outcome: ForgeOutcome, expected: [CardChange; 3]) {
    for (context, expect) in [
        CardContext::Wait,
        CardContext::Publication,
        CardContext::Activity,
    ]
    .into_iter()
    .zip(expected)
    {
        let actual = card_change(context, &outcome);
        if expect == CardChange::Unreachable("") {
            assert!(
                matches!(actual, CardChange::Unreachable(reason) if !reason.is_empty()),
                "{outcome:?}: {actual:?}"
            );
        } else {
            assert_eq!(actual, expect, "{outcome:?}");
        }
    }
}

fn exercise_forge(reader: Reader, dest: Destination, seed: impl Fn(ChangeStatus, Option<&str>)) {
    use CardChange::*;
    let pull = dest.pull(PR);
    let never = || Unreachable("");
    let outcome = |raw, log, intent, fast| {
        seed(raw, log);
        let snapshot = reader.status(&pull).unwrap();
        reader.wait(&pull, &snapshot, intent, fast)
    };
    let queued = || status(ChangeState::Open, vec![check(CheckState::Queued)]);
    let success = || status(ChangeState::Open, vec![check(CheckState::Success)]);

    assert_card_changes(
        outcome(queued(), None, WaitFor::Checks, false),
        [KeepWaiting, WaitOnChecks, never()],
    );
    assert_card_changes(
        outcome(success(), None, WaitFor::Checks, false),
        [Resume("checks passed"), CheckMergePolicy, never()],
    );
    assert_card_changes(
        outcome(success(), None, WaitFor::Merge, false),
        [KeepWaiting, never(), never()],
    );
    let mixed = || {
        status(
            ChangeState::Open,
            vec![check(CheckState::Failure), check(CheckState::Running)],
        )
    };
    assert_eq!(
        outcome(mixed(), Some(LOG), WaitFor::Checks, false),
        ForgeOutcome::ChecksPending
    );
    let failure = outcome(mixed(), Some(LOG), WaitFor::Either, true);
    assert_eq!(
        failure,
        ForgeOutcome::ChecksFailed {
            checks: vec![FailedCheck {
                name: "test".into(),
                url: Some("https://forge.example/check/7".into()),
                log: Ok(Some(LOG.into())),
            }],
        }
    );
    assert_card_changes(failure, [Resume("checks failed"), Requeue, Rework]);
    let merged = outcome(
        status(ChangeState::Merged, vec![]),
        None,
        WaitFor::Either,
        false,
    );
    assert_eq!(
        merged,
        ForgeOutcome::Merged {
            commit: Some(MERGE.into())
        }
    );
    assert_card_changes(merged, [Resume("merged"), Complete, Notify]);
    assert_card_changes(
        outcome(
            status(ChangeState::Closed, vec![]),
            None,
            WaitFor::Merge,
            false,
        ),
        [NeedsInput, NeedsInput, Notify],
    );

    let review = |raw, intent| {
        seed(raw, None);
        let snapshot = reader.status(&pull).unwrap();
        review_gate(dest.kind, intent, &snapshot, || {
            assert_eq!(
                dest.kind,
                ForgeKind::GitHub,
                "GitLab must not read head approval"
            );
            Ok(review_outcome(&snapshot, reported_approval(&snapshot)))
        })
        .unwrap()
    };

    assert_card_changes(
        review(status(ChangeState::Draft, vec![]), MergeIntent::WhenReady).unwrap(),
        [never(), WaitOnReview(None), never()],
    );
    assert_eq!(review(success(), MergeIntent::WhenReady), None);
    let mut approved = success();
    approved.review_decision = Some("APPROVED".into());
    let approval = review(approved, MergeIntent::AfterApproval).unwrap();
    match dest.kind {
        ForgeKind::GitHub => {
            assert_eq!(approval, ForgeOutcome::Approved { head: HEAD.into() });
            assert_card_changes(approval, [never(), TryMerge, never()]);
            let mut changes = success();
            changes.review_decision = Some("CHANGES_REQUESTED".into());
            assert_card_changes(
                review(changes, MergeIntent::AfterApproval).unwrap(),
                [never(), WaitOnReview(None), Rework],
            );
        }
        ForgeKind::GitLab => {
            assert_eq!(
                approval,
                ForgeOutcome::WaitingForMaintainer { reason: MAINTAINER }
            );
            assert_card_changes(approval, [never(), WaitOnReview(Some(MAINTAINER)), never()]);
        }
    }
    for (event, expected) in [
        (EventKind::ChangesRequested, Rework),
        (EventKind::CheckFailed, Rework),
        (EventKind::Merged, Notify),
        (EventKind::Closed, Notify),
    ] {
        assert_eq!(
            card_change(CardContext::Activity, &event.outcome().unwrap()),
            expected
        );
    }
    assert_eq!(EventKind::Approved.outcome(), None); // No proof for a specific head.
    assert_eq!(EventKind::CheckFinished.outcome(), None); // No check rollup.
}

#[test]
fn card_changes_from_github_and_gitlab_test_forges() {
    macro_rules! run {
        ($adapter:ident, $host:literal) => {{
            let target = Target::new("example/project", "main");
            let forge = $adapter::new(target.clone(), "base".into());
            let dest = Destination {
                host: $host.into(),
                target,
                kind: forge.kind(),
            };
            exercise_forge(
                Reader::Forge(Arc::new(forge.clone())),
                dest,
                |status, log| {
                    forge.set_status(&PR.to_string(), status);
                    if let Some(log) = log {
                        forge.set_failed_log(&PR.to_string(), "test", log);
                    }
                },
            );
        }};
    }
    run!(GitHub, "github.com");
    run!(GitLab, "gitlab.example");
}
