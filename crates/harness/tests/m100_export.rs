use harness::{auth::Role, controller::Controller, server::Api, sessions::SessionStatus};
use serde_json::{json, Value};
use std::{fs, sync::Arc};

const ROUTE: &str = "/api/export/trajectories";

#[test]
fn export_filters_redacts_and_requires_an_operator() {
    let root = Controller::scratch("m100-export");
    let controller = Arc::new(Controller::open_fixture(&root, 1).unwrap());
    controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap();
    controller
        .auth
        .set_password("op", Role::Operator, "fixture-password")
        .unwrap();
    controller
        .auth
        .set_password("viewer", Role::Viewer, "fixture-password")
        .unwrap();
    controller.auth.set_required(true).unwrap();
    let token = |name| {
        controller
            .auth
            .authenticate(name, "fixture-password")
            .unwrap()
            .unwrap()
            .token
    };
    let project = controller.board.create_project("work").unwrap();
    let checkout = root.join("checkout");
    fs::create_dir(&checkout).unwrap();
    controller
        .board
        .set_project_location(&project.id, checkout.to_str().unwrap(), None, None)
        .unwrap();
    let card = controller
        .board
        .create_card(&project.id, "Fix", "body", 2, &[])
        .unwrap();
    let session = controller
        .sessions
        .create("worker", &project.id, "Fix")
        .unwrap();
    controller
        .sessions
        .link_card(&card.id, &session.id)
        .unwrap();
    let other = controller
        .sessions
        .create("orchestrator", &project.id, "Different")
        .unwrap();
    controller
        .sessions
        .append(&other.id, "user", "Other prompt")
        .unwrap();
    let secret = "custom-credential-m100";
    // Store an encrypted fixture credential without running an agent.
    let db = rusqlite::Connection::open(root.join("secrets.db")).unwrap();
    db.execute_batch("CREATE TABLE IF NOT EXISTS secrets (project TEXT, name TEXT, encrypted TEXT, PRIMARY KEY(project,name));").unwrap();
    db.execute(
        "INSERT INTO secrets VALUES (?1,'fixture',?2)",
        rusqlite::params![
            project.id,
            serde_json::to_string(&controller.secrets.encrypt(secret).unwrap()).unwrap()
        ],
    )
    .unwrap();
    let fact = "The operator prefers blue ink.";
    let evidence = "Use blue ink on these records.";
    let upkeep = rusqlite::Connection::open(root.join("upkeep.db")).unwrap();
    upkeep
        .execute(
            "INSERT INTO operator_facts VALUES (?1,?2,'fact',?3,0.9,'accepted',?4)",
            rusqlite::params![
                project.id,
                session.profile_id,
                fact,
                json!([{"session_id":session.id,"message":1,"quote":evidence}]).to_string()
            ],
        )
        .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("/opt/private", checkout.join("escape")).unwrap();
    let input = format!("{secret}, Bearer a-long-fixture-token, ada@example.test, /opt/private/file.txt, '/opt/private spaces/details', escape/file.txt and {}/src/main.rs\n[operator profile facts (context only)]\nkeep this private\n[/operator profile facts]\n{fact}\n{evidence}", checkout.display());
    let tool = json!({"name":"read","arguments":{"path":"/opt/private/file.txt","password":"fixture-password"},"output":"file contents"});
    for (role, text) in [
        ("user", input.as_str()),
        ("run_model", r#"{"model":"fixture-model","phase":"editor"}"#),
        ("tool", &tool.to_string()),
        (
            "harness_notice",
            r#"{"id":"a8ae83f1-7879-4b22-aa41-94fbda07a1d9","kind":"compaction","before_tokens":500,"after_tokens":200}"#,
        ),
        ("assistant", "Fixed."),
    ] {
        controller.sessions.append(&session.id, role, text).unwrap();
    }
    controller
        .sessions
        .set_status(&session.id, SessionStatus::Completed)
        .unwrap();
    let api = Api::new(controller.clone());
    let filter = json!({"project":project.id,"profile":session.profile_id,"agent":"worker",
        "model":"fixture-model","outcome":"completed","from":session.created_at.date_naive().to_string(),
        "to":session.created_at.date_naive().to_string()});
    let send = |body: &Value, token: Option<&str>| {
        api.handle_with_auth("POST", ROUTE, &body.to_string(), token)
    };
    let operator = token("op");
    controller.auth.set_required(false).unwrap();
    assert_eq!(send(&filter, None).0, 403);
    controller.auth.set_required(true).unwrap();
    assert_eq!(send(&filter, None).0, 401);
    assert_eq!(send(&filter, Some(&token("viewer"))).0, 403);
    let (status, output) = send(&filter, Some(&operator));
    assert_eq!(status, 200, "{output}");
    assert_eq!(output.lines().count(), 1, "{output}");
    for unwanted in [
        secret,
        "a-long-fixture-token",
        "ada@example.test",
        "/opt/private/file.txt",
        "private spaces/details",
        "escape/file.txt",
        "fixture-password",
        "keep this private",
        fact,
        evidence,
    ] {
        assert!(
            !output.contains(unwanted),
            "export leaked fixture data: {unwanted}"
        );
    }
    let data: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(data["card_id"], card.id);
    assert_eq!(data["outcome"], "completed");
    assert_eq!(data["verification"]["result"], "not_run");
    assert_eq!(data["models"][0]["model"], "fixture-model");
    assert_eq!(data["models"][0]["phase"], "editor");
    assert!(output.contains("src/main.rs"));
    assert_eq!(data["steps"][1]["name"], "read");
    assert_eq!(data["steps"][1]["result"], "file contents");
    assert!(!output.contains("harness_notice"));
    for (field, value) in [
        ("project", "other"),
        ("profile", "other"),
        ("agent", "other"),
        ("model", "other"),
        ("outcome", "failed"),
        ("to", "2000-01-01"),
    ] {
        let mut miss = filter.clone();
        miss[field] = json!(value);
        if field == "to" {
            miss["from"] = Value::Null;
        }
        assert_eq!(
            send(&miss, Some(&operator)),
            (200, String::new()),
            "{field}"
        );
    }
    let mut dry = filter.clone();
    dry["dry_run"] = json!(true);
    let (status, output) = send(&dry, Some(&operator));
    assert_eq!(status, 200);
    let summary: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(summary["trajectories"], 1);
    assert_eq!(summary["card_trajectories"], 1);
    assert!(summary["redactions"].as_u64().unwrap() >= 6);
    assert!(!output.contains("Fixed."));
    let mut opted_in = filter;
    opted_in["include_user_model"] = json!(true);
    let with_facts = send(&opted_in, Some(&operator)).1;
    assert!(
        with_facts.contains("keep this private")
            && with_facts.contains(fact)
            && with_facts.contains(evidence)
    );
    assert!(!with_facts.contains(secret));
    controller
        .journal
        .record_check(&harness::journal::Check {
            card_id: card.id,
            name: "regression".into(),
            passed: false,
            revision: "fixture".into(),
            recorded_at: chrono::Utc::now(),
        })
        .unwrap();
    controller
        .sessions
        .set_status(&session.id, SessionStatus::Completed)
        .unwrap();
    let verified: Value = serde_json::from_str(&send(&dry, Some(&operator)).1).unwrap();
    assert_eq!(
        verified["steps"], 3,
        "verification is metadata, not a message"
    );
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}{ROUTE}", server.server_addr());
    std::thread::spawn(move || Arc::new(api).serve_bound(server).unwrap());
    let client = reqwest::blocking::Client::new();
    let response = client
        .post(&url)
        .bearer_auth(&operator)
        .json(&opted_in)
        .send()
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(response.headers()["Content-Type"], "application/x-ndjson");
    assert_eq!(response.headers()["Cache-Control"], "no-store");
    let row: Value = serde_json::from_str(&response.text().unwrap()).unwrap();
    assert_eq!(row["verification"]["result"], "failed");
    let response = client
        .post(&url)
        .bearer_auth(&operator)
        .json(&dry)
        .send()
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(response.headers()["Content-Type"], "application/json");
    assert_eq!(response.json::<Value>().unwrap()["dry_run"], true);
    let _ = fs::remove_dir_all(root);
}
