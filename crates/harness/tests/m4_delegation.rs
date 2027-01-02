use harness::board::Board;
use harness::budget::{Budget, BudgetLedger};
use harness::delegation::{ChildSpec, Delegation};
use harness::fixture::DisposableRepo;
use harness::messaging::{Channel, Messaging};

#[test]
fn child_inherits_limits_and_cannot_publish_or_accept_contracts() {
    let repo = DisposableRepo::new("m4-delegation");
    let board = Board::open_in_memory().unwrap();
    let budgets = BudgetLedger::open_in_memory().unwrap();
    let ws = repo.workspace();
    let path = repo.path("delegation.sqlite");
    let delegation = Delegation::open(&path, &board, &budgets, &ws).unwrap();
    let project = board.create_project("Demo").unwrap();
    let parent = board
        .create_card(&project.id, "Feature", "", 0, &[])
        .unwrap();
    let budget = Budget::bounded(30, 12, 1);
    budgets.set_budget(&parent.id, &budget).unwrap();
    delegation
        .name_owner(&parent.id, "owner", &["app.rs", "parser.rs"])
        .unwrap();
    let v1 = delegation
        .accept_contract(&parent.id, "owner", None, "output v1")
        .unwrap();
    let spec = |files| ChildSpec {
        title: "API",
        worker: "api",
        deliverable: "Return output",
        files,
        dependencies: &[],
    };
    let app = ["app.rs"];
    let config = ["config.rs"];
    assert!(delegation.delegate(&parent.id, "api", spec(&app)).is_err());
    assert!(delegation
        .delegate(&parent.id, "owner", spec(&config))
        .is_err());
    let child = delegation
        .delegate(&parent.id, "owner", spec(&app))
        .unwrap();
    assert_eq!(child.parent_id, parent.id);
    assert_eq!(child.deliverable, "Return output");
    assert_eq!(child.contract, v1);
    assert_eq!(child.budget, budget);
    assert_eq!(budgets.budget(&child.card_id).unwrap(), budget);
    assert_eq!(ws.claim_state("app.rs").unwrap().unwrap().owner, "api");
    assert!(delegation
        .edit_child(&child.card_id, "api", "app.rs", "draft")
        .is_err());
    board.ready(&child.card_id).unwrap();
    board.mark_running(&child.card_id).unwrap();
    assert!(delegation
        .edit_child(&child.card_id, "owner", "app.rs", "wrong actor")
        .is_err());
    assert!(delegation
        .edit_child(&child.card_id, "api", "parser.rs", "outside scope")
        .is_err());
    delegation
        .edit_child(&child.card_id, "api", "app.rs", "assigned edit\n")
        .unwrap();
    let mail = Messaging::open_in_memory().unwrap();
    let api = mail.worker(&project.id, "api").unwrap();
    let feature = Channel::Feature(parent.id.clone());
    api.join(&feature).unwrap();
    api.post(&feature, "Proposed: output v2", &[]).unwrap();
    assert_eq!(delegation.contract(&parent.id).unwrap(), v1);
    assert!(delegation
        .accept_contract(&parent.id, "api", Some(1), "output v2")
        .is_err());
    let v2 = delegation
        .accept_contract(&parent.id, "owner", Some(1), "output v2")
        .unwrap();
    assert!(delegation
        .accept_contract(&parent.id, "owner", Some(1), "stale proposal")
        .is_err());
    assert_eq!(v2.version, 2);
    assert_eq!(delegation.children(&parent.id).unwrap()[0].contract, v1);
    drop(delegation);
    let restored = Delegation::open(&path, &board, &budgets, &ws).unwrap();
    assert_eq!(restored.contract(&parent.id).unwrap(), v2);
    assert_eq!(restored.contract_revision(&parent.id, 1).unwrap(), v1);
    assert!(restored.authorize_target(&child.card_id, "api").is_err());
    assert!(restored.authorize_target(&child.card_id, "owner").is_err());
    assert!(restored.authorize_target(&parent.id, "api").is_err());
    restored.authorize_target(&parent.id, "owner").unwrap();
}

#[test]
fn delegation_rollback_releases_all_claims_and_preserves_root_error() {
    use harness::store::{ClaimStore, MemoryStore};
    use harness::types::{ClaimError, FileClaim};
    use harness::workspace::Workspace;
    use std::sync::Arc;

    #[derive(Debug)]
    struct FailingStore {
        inner: MemoryStore,
        fail_insert: &'static str,
        fail_remove: &'static str,
    }

    impl ClaimStore for FailingStore {
        fn insert(&self, claim: &FileClaim) -> Result<(), ClaimError> {
            if claim.path == self.fail_insert {
                return Err(ClaimError::Io("claim boom".into()));
            }
            self.inner.insert(claim)
        }

        fn get(&self, path: &str) -> Result<Option<FileClaim>, ClaimError> {
            self.inner.get(path)
        }

        fn cas(&self, path: &str, expected: u64, claim: FileClaim) -> Result<(), ClaimError> {
            self.inner.cas(path, expected, claim)
        }

        fn remove(&self, path: &str, expected: u64) -> Result<(), ClaimError> {
            if path == self.fail_remove {
                return Err(ClaimError::Io("release boom".into()));
            }
            self.inner.remove(path, expected)
        }

        fn list(&self) -> Result<Vec<FileClaim>, ClaimError> {
            self.inner.list()
        }
    }

    let repo = DisposableRepo::new("m4-delegation-rollback");
    let board = Board::open_in_memory().unwrap();
    let budgets = BudgetLedger::open_in_memory().unwrap();
    let store = Arc::new(FailingStore {
        inner: MemoryStore::new(),
        fail_insert: "config.rs",
        fail_remove: "app.rs",
    });
    let ws = Workspace::with_store(repo.root.clone(), store);
    let path = repo.path("delegation.sqlite");
    let delegation = Delegation::open(&path, &board, &budgets, &ws).unwrap();
    let project = board.create_project("Demo").unwrap();
    let parent = board
        .create_card(&project.id, "Feature", "", 0, &[])
        .unwrap();
    budgets
        .set_budget(&parent.id, &Budget::bounded(30, 12, 1))
        .unwrap();
    delegation
        .name_owner(&parent.id, "owner", &["app.rs", "parser.rs", "config.rs"])
        .unwrap();
    delegation
        .accept_contract(&parent.id, "owner", None, "output v1")
        .unwrap();

    let files = ["app.rs", "parser.rs", "config.rs"];
    let err = delegation
        .delegate(
            &parent.id,
            "owner",
            ChildSpec {
                title: "API",
                worker: "api",
                deliverable: "Return output",
                files: &files,
                dependencies: &[],
            },
        )
        .unwrap_err();

    assert!(
        err.contains("claim boom"),
        "expected root error to be preserved, got: {err}"
    );
    assert!(
        ws.claim_state("parser.rs").unwrap().is_none(),
        "rollback must release remaining claims even after an earlier release fails"
    );
    assert!(
        ws.claim_state("app.rs").unwrap().is_some(),
        "failed release for app.rs remains recorded"
    );
}
