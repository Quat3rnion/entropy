//! M2.4 acceptance: persisted bounded limits, no hidden boundless caps,
//! explicit unknown cost, cancellability and capacity release on blockers.

use harness::budget::{Budget, BudgetLedger, RunStatus, Usage};

#[test]
fn bounded_run_pauses_at_the_limit_across_restart() {
    let path = BudgetLedger::scratch("m2-4-bounded");
    {
        let ledger = BudgetLedger::open(&path).unwrap();
        ledger
            .set_budget("card-1", &Budget::bounded(600, 2, 3))
            .unwrap();
        ledger
            .add_usage(
                "card-1",
                &Usage {
                    calls: 1,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(ledger.status("card-1").unwrap(), RunStatus::Active);
    }
    {
        let restarted = BudgetLedger::open(&path).unwrap();
        assert_eq!(restarted.usage("card-1").unwrap().calls, 1);
        restarted
            .add_usage(
                "card-1",
                &Usage {
                    calls: 1,
                    retries: 3,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(matches!(
            restarted.status("card-1").unwrap(),
            RunStatus::Paused(_)
        ));
        assert_eq!(restarted.usage("card-1").unwrap().cost_report(), "unknown");
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn boundless_run_has_no_hidden_cap_and_releases_capacity_on_blocker() {
    let ledger = BudgetLedger::open_in_memory().unwrap();
    ledger.set_budget("card-2", &Budget::boundless()).unwrap();
    ledger
        .add_usage(
            "card-2",
            &Usage {
                calls: 1000,
                elapsed_secs: 100_000,
                retries: 500,
                cost: Some(1.25),
            },
        )
        .unwrap();
    assert_eq!(ledger.status("card-2").unwrap(), RunStatus::Active);
    assert_eq!(ledger.usage("card-2").unwrap().cost_report(), "1.2500");

    ledger.block("card-2", "missing tool").unwrap();
    assert_eq!(
        ledger.status("card-2").unwrap(),
        RunStatus::Blocked("missing tool".to_string())
    );
    ledger.unblock("card-2").unwrap();
    assert_eq!(ledger.status("card-2").unwrap(), RunStatus::Active);

    ledger.cancel("card-2").unwrap();
    assert_eq!(ledger.status("card-2").unwrap(), RunStatus::Canceled);
}
