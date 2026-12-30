use super::*;

#[cfg(test)]
mod move_hint_tests {
    use super::*;
    use crate::{controller::Controller, server::Api};
    use serde_json::{json, Map, Value};
    use std::sync::Arc;

    #[test]
    fn workflow_hints_match_the_phase_transitions() {
        use CardStatus::*;
        let statuses = [
            Draft, Ready, Running, PlanReady, Paused, Blocked, Review, Done, Canceled, Triage,
            Todo, Archived,
        ];
        let controller =
            Arc::new(Controller::open_fixture(&Controller::scratch("card-moves"), 1).unwrap());
        let api = Api::new(controller.clone());
        let board = &controller.board;
        let project = board.create_project("move hint parity").unwrap();
        let card = board.create_card(&project.id, "card", "", 0, &[]).unwrap();
        let view = |id: &str| {
            let (status, body) = api.handle("GET", &format!("/api/cards/{id}"), "");
            assert_eq!(status, 200, "{body}");
            serde_json::from_str::<Value>(&body).unwrap()
        };
        let mut fixture = Map::new();
        for from in statuses {
            for to in statuses {
                let mut setup = card.clone();
                setup.status = from;
                Board::save(&*board.lock().unwrap(), &setup).unwrap();
                let report = view(&card.id);
                let accepted = report["allowed_moves"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(to));
                assert_eq!(
                    accepted,
                    board.transition(&card.id, to, "card.moved").is_ok(),
                    "{from:?} -> {to:?}"
                );
                fixture.insert(from.as_str().into(), json!({
                    "status": from, "allowed_moves": report["allowed_moves"], "allowed_actions": report["allowed_actions"],
                }));
            }
        }

        let parent = board
            .create_card(&project.id, "open parent", "", 0, &[])
            .unwrap();
        let mut waiting = card;
        waiting.status = Todo;
        Board::save(&*board.lock().unwrap(), &waiting).unwrap();
        board.add_dependency(&waiting.id, &parent.id).unwrap();
        assert_eq!(
            board
                .block_card(&waiting.id, BlockKind::Dependency, "wait for parent")
                .unwrap()
                .status,
            Todo
        );
        let report = view(&waiting.id);
        assert_eq!(
            report["allowed_actions"],
            json!(["cancel", "unblock", "promote", "archive"])
        );
        assert!(board.unblock_card(&waiting.id).is_ok());
        fixture.insert("blocked_todo".into(), json!({
            "status": Todo, "allowed_moves": report["allowed_moves"], "allowed_actions": report["allowed_actions"],
        }));

        let mut fixture = Value::Object(fixture);
        fixture.sort_all_objects();
        if std::env::var("ENTROPY_GENERATE_PANEL").as_deref() == Ok("1") {
            crate::contract_output::write(
                "controller-card-moves.json",
                &format!("{}\n", serde_json::to_string_pretty(&fixture).unwrap()),
            )
            .unwrap();
        }
    }
}

#[cfg(test)]
mod poison_tests {
    use super::*;

    fn poison(run: impl FnOnce() + Send) {
        std::thread::scope(|scope| assert!(scope.spawn(run).join().is_err()));
    }

    #[test]
    fn a_panic_under_the_store_lock_leaves_the_store_usable() {
        let board = Board::open_in_memory().unwrap();

        board
            .lock()
            .unwrap()
            .execute_batch("CREATE TABLE poison_probe(x)")
            .unwrap();
        poison(|| {
            let mut conn = board.lock().unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO poison_probe VALUES (1)", [])
                .unwrap();
            panic!("injected panic");
        });
        assert!(board.projects().unwrap().is_empty());
        board.create_project("after").unwrap();
        assert_eq!(board.projects().unwrap().len(), 1);
        poison(|| {
            let _location = board.lock_project_locations().unwrap();
            panic!("injected panic");
        });
        drop(board.lock_project_locations().unwrap());
        let rows: i64 = board
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM poison_probe", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }
}

#[cfg(test)]
mod event_index_tests {
    use super::*;

    #[test]
    fn per_card_event_reads_use_the_card_index() {
        let dir = crate::controller::Controller::scratch("events-card-index");
        std::fs::create_dir_all(&dir).unwrap();
        let board = Board::open(&dir.join("board.db")).unwrap();
        let conn = board.lock().unwrap();
        for query in [
            // The dispatch hold, read for every card of the board.
            "SELECT kind FROM events WHERE card_id = ?1
             AND kind IN ('dispatch.hold', 'dispatch.hold_cleared') ORDER BY seq DESC LIMIT 1",
            "SELECT detail FROM events WHERE card_id=?1 AND kind='attempt.run_outcome'
             ORDER BY seq DESC LIMIT 1",
            "SELECT kind, detail FROM events WHERE card_id=?1 ORDER BY seq",
            "SELECT MAX(seq) FROM events WHERE card_id=?1 AND kind='attempt.reserved'",
        ] {
            let plan: Vec<String> = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
                .unwrap()
                .query_map(["card"], |row| row.get(3))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert!(
                plan.iter().any(|step| step.contains("events_card")),
                "{query}: {plan:?}"
            );
        }
    }
}
