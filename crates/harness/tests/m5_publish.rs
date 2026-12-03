//! Publish acceptance tests with a clean verifier and two in-process forges.

use chrono::Utc;
use harness::{
    attribution::Delta,
    board::{Card, CardStatus},
    fixture::DisposableRepo,
    forge::{
        ForgeError, ForgeKind, GitHub, GitLab, Review, ReviewState, Scope, ScopedToken, Target,
    },
    policy::{Policy, ProjectPolicy},
    publish::{CandidateState, PublishError, Published, Publisher},
    types::revision_of,
};

const CHECK: &str = "grep -qx 'fixed' parser.rs";
const SECOND_CHECK: &str = "test -f app.rs";

fn target() -> Target {
    Target::new("fixture-project", "main")
}

fn policy(mode: Policy) -> ProjectPolicy {
    ProjectPolicy::new(mode, [CHECK, SECOND_CHECK], ["app.rs"]).unwrap()
}

fn card() -> Card {
    Card {
        owner_profile: "general".into(),
        id: "fix-parser".into(),
        project_id: target().project_id,
        title: "Fix parser".into(),
        body: String::new(),
        status: CardStatus::Review,
        priority: 0,
        dependencies: vec![],
        created_at: Utc::now(),
        plan: None,
        recipe: None,
    }
}

fn delta(repo: &DisposableRepo, path: &str, after: &str) -> Delta {
    Delta {
        card_id: card().id,
        path: path.into(),
        owner: "worker".into(),
        claim_generation: 1,
        base_revision: repo.baseline_revision(path),
        result_revision: revision_of(after.as_bytes()),
        after: after.into(),
        recorded_at: Utc::now(),
    }
}

fn assert_landed(publisher: &Publisher, id: &str, review: &Review, kind: ForgeKind, parser: &str) {
    let record = publisher.record(id).unwrap();
    assert_eq!(review.kind, kind);
    assert_eq!(review.change, record.change);
    assert_eq!(review.change.files["parser.rs"], parser);
    assert_eq!(
        review.state,
        ReviewState::Merged {
            revision: id.into()
        }
    );
    assert_eq!(record.state, CandidateState::Merged(review.clone()));
    assert_eq!(record.checks.len(), 2);
    assert_eq!(record.checks[0].command, CHECK);
    assert_eq!(record.checks[1].command, SECOND_CHECK);
    assert_eq!(
        record.checks[0].base,
        harness::verifier::CheckOutcome::Failed
    );
    assert!(record.checks.iter().all(|check| {
        check.candidate == harness::verifier::CheckOutcome::Passed
            && check.base_revision == record.change.base
    }));
    println!(
        "{kind:?} verified merge: remote={}, base={}, candidate={}, landed={id}, checks={:?}",
        review.id, record.change.base, record.change.candidate_id, record.checks,
    );
}

macro_rules! forge_flow {
    ($test:ident, $adapter:ident, $kind:ident) => {
        #[test]
        fn $test() {
            let repo = DisposableRepo::new(stringify!($test));
            let db = repo.path("publisher.sqlite");
            let remote = $adapter::new(target(), repo.head());
            let open = || {
                Publisher::open(&db, target(), policy(Policy::HumanApproval))
                    .unwrap()
                    .with_forge(
                        remote.clone(),
                        ScopedToken::new(ForgeKind::$kind, target(), Scope::Merge),
                    )
            };
            let changes = [delta(&repo, "parser.rs", "fixed\n")];
            let mut publisher = open();
            let first = publisher.prepare(&repo, &card(), &changes, None).unwrap();
            remote.lose_next_draft_response();
            let Published::NeedsApproval(Some(draft)) = publisher.publish(&first).unwrap() else {
                panic!("expected draft awaiting approval");
            };
            assert_eq!(draft.state, ReviewState::Draft);
            assert_eq!(remote.review_count(), 1);
            drop(publisher);
            let mut publisher = open();
            assert_eq!(
                publisher.publish(&first).unwrap(),
                Published::NeedsApproval(Some(draft.clone()))
            );
            assert_eq!(remote.review_count(), 1);
            let returned = publisher.return_for_revision(&first).unwrap();
            assert_eq!(returned.id, draft.id);
            assert_eq!(returned.state, ReviewState::Returned);
            assert!(matches!(
                publisher.publish(&first),
                Err(PublishError::Returned)
            ));

            let revised = "fixed\nrevised after review\n";
            let revised_changes = [delta(&repo, "parser.rs", revised)];
            let id = publisher
                .prepare(&repo, &card(), &revised_changes, None)
                .unwrap();
            assert_ne!(id, first);
            assert!(matches!(
                publisher.publish(&id).unwrap(),
                Published::NeedsApproval(Some(_))
            ));
            publisher.approve(&id, "operator").unwrap();
            drop(publisher);
            let mut publisher = open();
            remote.lose_next_merge_response();
            let Published::Merged(merged) = publisher.publish(&id).unwrap() else {
                panic!("expected verified merge");
            };
            assert_landed(&publisher, &id, &merged, ForgeKind::$kind, revised);
            assert_eq!(remote.target_revision(), id);
            assert_eq!(publisher.publish(&id).unwrap(), Published::Merged(merged));
            assert_eq!(remote.review_count(), 2);
            println!(
                "{:?} recovered lost draft and merge responses; returned={first}",
                ForgeKind::$kind
            );
        }
    };
}

forge_flow!(github_review_retry_return_and_merge, GitHub, GitHub);
forge_flow!(gitlab_review_retry_return_and_merge, GitLab, GitLab);

#[test]
fn gitlab_denies_wrong_project_and_draft_only_merge_credentials() {
    let repo = DisposableRepo::new("m5-denied");
    let db = repo.path("publisher.sqlite");
    let remote = GitLab::new(target(), repo.head());
    let open = |token| {
        Publisher::open(&db, target(), policy(Policy::AutoMerge))
            .unwrap()
            .with_forge(remote.clone(), token)
    };
    let mut publisher = open(ScopedToken::new(
        ForgeKind::GitLab,
        Target::new("other-project", "main"),
        Scope::Merge,
    ));
    let changes = [delta(&repo, "parser.rs", "fixed\n")];
    let id = publisher.prepare(&repo, &card(), &changes, None).unwrap();
    assert!(matches!(
        publisher.publish(&id),
        Err(PublishError::Forge(ForgeError::Denied))
    ));
    assert_eq!(remote.review_count(), 0);
    drop(publisher);
    let mut publisher = open(ScopedToken::new(ForgeKind::GitLab, target(), Scope::Draft));
    assert!(matches!(
        publisher.publish(&id),
        Err(PublishError::Forge(ForgeError::Denied))
    ));
    assert_eq!(remote.review_count(), 1);
    assert_eq!(remote.target_revision(), repo.head());
    println!("GitLab denied wrong-project and draft-only merge credentials: {id}");
}

macro_rules! stale_flow {
    ($test:ident, $adapter:ident, $kind:ident, $during_merge:expr) => {
        #[test]
        fn $test() {
            let repo = DisposableRepo::new(stringify!($test));
            let db = repo.path("publisher.sqlite");
            let old_base = repo.head();
            let remote = $adapter::new(target(), old_base.clone());
            let open = || {
                Publisher::open(&db, target(), policy(Policy::AutoMerge))
                    .unwrap()
                    .with_forge(
                        remote.clone(),
                        ScopedToken::new(ForgeKind::$kind, target(), Scope::Merge),
                    )
            };
            let changes = [delta(&repo, "parser.rs", "fixed\n")];
            let mut publisher = open();
            let id = publisher.prepare(&repo, &card(), &changes, None).unwrap();
            repo.write("parser.rs", "new upstream parser\n");
            repo.git_ok(&["commit", "-qm", "target advanced", "--", "parser.rs"]);
            let advanced = repo.head();
            if $during_merge {
                remote.advance_on_next_merge(advanced.clone());
            } else {
                remote.advance(advanced.clone());
            }
            assert_eq!(
                publisher.publish(&id),
                Err(PublishError::Stale { expected: old_base.clone(), actual: advanced.clone() })
            );
            assert_eq!(remote.target_revision(), advanced);
            drop(publisher);
            let mut publisher = open();
            // Even returning the target to the old base cannot revive invalidated evidence.
            remote.advance(old_base.clone());
            assert_eq!(
                publisher.publish(&id),
                Err(PublishError::Stale { expected: old_base.clone(), actual: advanced.clone() })
            );
            assert_eq!(publisher.record(&id).unwrap().state, CandidateState::Stale { actual: advanced.clone() });
            println!("{:?} rejected stale candidate: base={old_base}, target={advanced}, candidate={id}, race={}", ForgeKind::$kind, $during_merge);
            remote.advance(advanced);
            assert!(matches!(
                publisher.prepare(&repo, &card(), &changes, None),
                Err(PublishError::InvalidCandidate)
            ));
            let rebased = [delta(&repo, "parser.rs", "fixed\nnew upstream parser\n")];
            let rebuilt = publisher.prepare(&repo, &card(), &rebased, None).unwrap();
            assert_ne!(rebuilt, id);
            let Published::Merged(merged) = publisher.publish(&rebuilt).unwrap() else {
                panic!("expected rebuilt, rechecked merge");
            };
            assert_landed(
                &publisher,
                &rebuilt,
                &merged,
                ForgeKind::$kind,
                "fixed\nnew upstream parser\n",
            );
        }
    };
}

stale_flow!(github_rejects_advance_at_merge, GitHub, GitHub, true);
stale_flow!(
    gitlab_rejects_already_advanced_target,
    GitLab,
    GitLab,
    false
);

#[test]
fn patch_only_and_draft_policies_cannot_be_weakened() {
    let repo = DisposableRepo::new("m5-policies");
    let changes = [delta(&repo, "parser.rs", "fixed\n")];
    let mut offline = Publisher::open(
        &repo.path("patch.sqlite"),
        target(),
        policy(Policy::PatchOnly),
    )
    .unwrap();
    let id = offline
        .prepare(&repo, &card(), &changes, Some(Policy::AutoMerge))
        .unwrap();
    let Published::Patch(patch) = offline.publish(&id).unwrap() else {
        panic!("expected offline patch");
    };
    assert_eq!(patch.files["parser.rs"], "fixed\n");
    println!("PatchOnly: {id} exported with no forge configured");

    let remote = GitHub::new(target(), repo.head());
    let db = repo.path("draft.sqlite");
    let mut publisher = Publisher::open(&db, target(), policy(Policy::DraftPrMr))
        .unwrap()
        .with_forge(
            remote.clone(),
            ScopedToken::new(ForgeKind::GitHub, target(), Scope::Merge),
        );
    let id = publisher
        .prepare(&repo, &card(), &changes, Some(Policy::HumanApproval))
        .unwrap();
    let Published::Draft(draft) = publisher.publish(&id).unwrap() else {
        panic!("expected draft only");
    };
    assert_eq!(draft.state, ReviewState::Draft);
    assert!(matches!(
        publisher.approve(&id, "operator"),
        Err(PublishError::ApprovalNotRequired)
    ));
    assert_eq!(remote.target_revision(), repo.head());
    assert!(matches!(
        Publisher::open(&db, target(), policy(Policy::AutoMerge)),
        Err(PublishError::ConfigurationChanged)
    ));
    println!("DraftPrMr: {id} stayed draft despite weaker card policy and merge credential");
}

#[test]
fn governing_edit_needs_human_under_prior_policy_and_all_prior_checks() {
    let repo = DisposableRepo::new("m5-governing");
    let remote = GitHub::new(target(), repo.head());
    let prior = ProjectPolicy::new(
        Policy::AutoMerge,
        [CHECK, "grep -q 'pub fn' app.rs"],
        ["app.rs"],
    )
    .unwrap();
    let mut publisher = Publisher::open(&repo.path("publisher.sqlite"), target(), prior)
        .unwrap()
        .with_forge(
            remote.clone(),
            ScopedToken::new(ForgeKind::GitHub, target(), Scope::Merge),
        );
    let fails = [
        delta(&repo, "parser.rs", "fixed\n"),
        delta(&repo, "app.rs", "removed\n"),
    ];
    let id = publisher.prepare(&repo, &card(), &fails, None).unwrap();
    assert!(matches!(
        publisher.publish(&id),
        Err(PublishError::ChecksNotGreen)
    ));
    assert_eq!(remote.review_count(), 0);

    let passes = [
        delta(&repo, "parser.rs", "fixed\n"),
        delta(&repo, "app.rs", "pub fn new() {}\n"),
    ];
    let id = publisher.prepare(&repo, &card(), &passes, None).unwrap();
    assert_eq!(
        publisher.publish(&id).unwrap(),
        Published::NeedsApproval(None)
    );
    assert_eq!(remote.review_count(), 0);
    publisher.approve(&id, "operator").unwrap();
    assert!(matches!(
        publisher.publish(&id).unwrap(),
        Published::Merged(_)
    ));
    println!("AutoMerge governing edit: failed prior check rejected; passing edit {id} needed human approval");
}

#[test]
fn card_can_tighten_auto_merge_to_patch_only() {
    let repo = DisposableRepo::new("m5-tighten");
    let mut publisher = Publisher::open(
        &repo.path("publish.sqlite"),
        target(),
        policy(Policy::AutoMerge),
    )
    .unwrap();
    let changes = [delta(&repo, "parser.rs", "fixed\n")];
    let id = publisher
        .prepare(&repo, &card(), &changes, Some(Policy::PatchOnly))
        .unwrap();
    assert!(matches!(
        publisher.publish(&id).unwrap(),
        Published::Patch(_)
    ));
    assert!(matches!(
        publisher.prepare(&repo, &card(), &changes, Some(Policy::AutoMerge)),
        Err(PublishError::CandidatePolicyChanged)
    ));
    println!("Card tightened AutoMerge to PatchOnly: {id}");
}
