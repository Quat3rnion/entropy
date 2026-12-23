#![cfg(target_os = "linux")]

use harness::controller::Controller;
use harness::server::Api;
use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use harness::workspace::Workspace;
use serde_json::{json, Value};
use std::os::unix::fs::MetadataExt;
use std::{fs, path::PathBuf, sync::Arc};

struct Fixture {
    dir: PathBuf,
    work: PathBuf,
    controller: Arc<Controller>,
    project: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = Controller::scratch("m72-file-transfer");
        let controller = Arc::new(Controller::open_fixture(&dir.join("state"), 1).unwrap());
        let project = controller.board.create_project("alpha").unwrap().id;
        let work = dir.join("work");
        fs::create_dir(&work).unwrap();
        controller.messaging.worker(&project, "reader").unwrap();
        Self {
            dir,
            work,
            controller,
            project,
        }
    }

    fn tool(&self, agent: &str, tool: Value) -> Result<Value, String> {
        self.call(agent, "agent_message", json!({"tool": tool}))
            .map(|output| serde_json::from_str(&output).unwrap())
    }

    fn call(&self, agent: &str, name: &str, args: Value) -> Result<String, String> {
        let ctx = ToolContext {
            root: self.work.clone(),
            workspace: Arc::new(Workspace::new(self.work.clone())),
            card_id: "test-card".into(),
            owner: agent.into(),
            services: ToolServices {
                messaging: Some(self.controller.messaging.clone()),
                project: Some(self.project.clone()),
                state_dir: Some(self.controller.dir.clone()),
                ..Default::default()
            },
            board: Some(self.controller.board.clone()),
            journal: None,
        };
        ToolRegistry::builtins()
            .call(
                name,
                &args,
                &ctx,
                &ToolEgress {
                    policy: NetworkPolicy::Offline,
                },
            )
            .map_err(|err| err.to_string())
            .map(|result| result.output)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn send_and_read_deliver_once_and_deduplicate_content() {
    let f = Fixture::new();
    fs::write(f.work.join("note.txt"), b"hello").unwrap();
    for _ in 0..2 {
        f.tool("writer", json!({"tool":"send","recipient":"reader","body":"Here is the file.","files":["note.txt"]})).unwrap();
    }
    let first = f.tool("reader", json!({"tool":"read"})).unwrap();
    assert_eq!(first.as_array().unwrap().len(), 2);
    assert_eq!(
        first[0]["message"]["files"][0]["sha256"],
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
    let id = first[0]["message"]["id"].as_i64().unwrap();
    let relative = format!("inbox/{id}/note.txt");
    assert_eq!(first[0]["delivered_paths"][0], format!("~/{relative}"));
    let inbox = f
        .controller
        .dir
        .join("workstations")
        .join(&f.project)
        .join("reader/home");
    let file = inbox.join(&relative);
    assert_eq!(fs::read(&file).unwrap(), b"hello");
    assert!(fs::metadata(&file).unwrap().permissions().readonly());
    assert_eq!(first, f.tool("reader", json!({"tool":"read"})).unwrap());
    assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
    let stats = Api::new(f.controller.clone()).handle("GET", "/api/transfers/stats", "");
    assert_eq!(stats.0, 200);
    let stats: Value = serde_json::from_str(&stats.1).unwrap();
    assert_eq!(stats["blobs"], 1);
    assert_eq!(stats["bytes"], 5);
    assert_eq!(stats["references"], 2);
    let blob = f
        .controller
        .dir
        .join("transfers")
        .join(first[0]["message"]["files"][0]["sha256"].as_str().unwrap());
    assert_eq!(
        fs::metadata(file).unwrap().ino(),
        fs::metadata(blob).unwrap().ino()
    );
    assert_eq!(
        f.tool("other", json!({"tool":"read","id":id})).unwrap(),
        json!([])
    );
    f.tool("reader", json!({"tool":"process","id":id,"delivery":"ack"}))
        .unwrap();
    assert_eq!(
        f.tool("reader", json!({"tool":"read","id":id})).unwrap()[0],
        first[0]
    );
}

#[test]
fn a_confined_terminal_can_read_but_cannot_modify_the_inbox() {
    let f = Fixture::new();
    fs::write(f.work.join("message.txt"), b"hello").unwrap();
    let id = f
        .tool(
            "writer",
            json!({"tool":"send","recipient":"reader","files":["message.txt"]}),
        )
        .unwrap()
        .as_i64()
        .unwrap();
    f.tool("reader", json!({"tool":"read","id":id})).unwrap();
    let path = format!("$HOME/inbox/{id}/message.txt");
    let result = f
        .call(
            "reader",
            "managed_shell",
            json!({"command":format!(
                "cat \"{path}\"; if chmod u+w \"{path}\" || rm -f \"{path}\"; then exit 1; fi"
            )}),
        )
        .unwrap();
    assert!(result.starts_with("exit 0 "), "{result}");
    assert!(result.contains("hello"), "{result}");
}

#[test]
fn refuses_paths_and_recipients_outside_the_callers_scope() {
    let f = Fixture::new();
    let other = f.controller.board.create_project("beta").unwrap().id;
    f.controller
        .messaging
        .worker(&other, "other-agent")
        .unwrap();
    let outside = f.dir.join("outside");
    fs::write(&outside, b"private").unwrap();
    std::os::unix::fs::symlink(&outside, f.work.join("outside-link")).unwrap();
    for path in [outside.to_str().unwrap(), "../outside", "outside-link"] {
        assert!(f
            .tool(
                "writer",
                json!({"tool":"send","recipient":"reader","files":[path]})
            )
            .unwrap_err()
            .contains("caller"));
    }
    fs::write(f.work.join("ok"), b"test").unwrap();
    assert!(f
        .tool(
            "writer",
            json!({"tool":"send","recipients":["reader","other-agent"],"files":["ok"]})
        )
        .unwrap_err()
        .contains("caller's project"));
    let home = f
        .controller
        .dir
        .join("workstations")
        .join(&f.project)
        .join("writer/home");
    fs::write(home.join("result"), b"test").unwrap();
    std::os::unix::fs::symlink(home.join("result"), f.work.join("inside-link")).unwrap();
    f.tool(
        "writer",
        json!({"tool":"send","recipients":["reader","operator"],"files":["~/result", "inside-link"]}),
    )
    .unwrap();
    let out = f.tool("reader", json!({"tool":"read"})).unwrap();
    assert_eq!(out[0]["delivered_paths"].as_array().unwrap().len(), 2);
    assert_eq!(f.controller.messaging.transfer_stats().unwrap().blobs, 1);
}

#[test]
fn settings_patch_preserves_other_limits_and_rejects_oversized_messages() {
    let f = Fixture::new();
    let api = Api::new(f.controller.clone());
    let url = format!("/api/projects/{}/settings", f.project);
    assert_eq!(
        api.handle("PATCH", &url, r#"{"transfers":{"max_file_bytes":4}}"#)
            .0,
        200
    );
    let (status, body) = api.handle("PATCH", &url, r#"{"transfers":{"max_message_bytes":6}}"#);
    assert_eq!(status, 200, "{body}");
    let config: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        config["transfers"],
        json!({"max_file_bytes":4,"max_message_bytes":6,"retention_days":30})
    );
    fs::write(f.work.join("five"), b"12345").unwrap();
    fs::write(f.work.join("four"), b"1234").unwrap();
    fs::write(f.work.join("three"), b"123").unwrap();
    assert!(f
        .tool(
            "writer",
            json!({"tool":"send","recipient":"reader","files":["five"]})
        )
        .unwrap_err()
        .contains("max_file_bytes"));
    assert!(f
        .tool(
            "writer",
            json!({"tool":"send","recipient":"reader","files":["four","three"]})
        )
        .unwrap_err()
        .contains("max_message_bytes"));
    assert_eq!(f.controller.messaging.transfer_stats().unwrap().blobs, 0);
    assert_eq!(f.tool("reader", json!({"tool":"read"})).unwrap(), json!([]));
}

#[test]
fn operator_upload_and_viewer_download_and_list_respect_auth_and_scope() {
    use harness::auth::Role;
    let f = Fixture::new();
    let auth = &f.controller.auth;
    auth.setup_owner("owner", "test-password").unwrap().unwrap();
    for (name, role) in [("viewer", Role::Viewer), ("operator", Role::Operator)] {
        auth.set_password(name, role, "test-password").unwrap();
    }
    let viewer = auth
        .authenticate("viewer", "test-password")
        .unwrap()
        .unwrap()
        .token;
    let operator = auth
        .authenticate("operator", "test-password")
        .unwrap()
        .unwrap()
        .token;
    auth.set_required(true).unwrap();
    let card = f
        .controller
        .board
        .create_card(&f.project, "test", "", 0, &[])
        .unwrap();
    let other = f.controller.board.create_project("beta").unwrap().id;
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let session = f
        .controller
        .sessions
        .create("reader", &f.project, "review")
        .unwrap();
    let url = format!("http://{}/api", server.server_addr());
    let api = Arc::new(Api::new(f.controller.clone()));
    std::thread::spawn(move || api.serve_bound(server).unwrap());
    let http = reqwest::blocking::Client::new();
    let data = [0, 255, 3];
    let form = || {
        reqwest::blocking::multipart::Form::new()
        .text("metadata", json!({"project":f.project, "card":card.id, "channel":"build", "recipient":"reader", "body":"hello"}).to_string())
        .part("files", reqwest::blocking::multipart::Part::bytes(data.to_vec()).file_name("file.bin"))
    };
    assert_eq!(
        http.post(format!("{url}/messages"))
            .multipart(form())
            .send()
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        http.post(format!("{url}/messages"))
            .bearer_auth(&viewer)
            .multipart(form())
            .send()
            .unwrap()
            .status(),
        403
    );
    let sent = http
        .post(format!("{url}/messages"))
        .bearer_auth(&operator)
        .multipart(form())
        .send()
        .unwrap();
    assert_eq!(sent.status(), 201, "{sent:?}");
    let messages = format!(
        "{url}/messages?project={}&card={}&channel=build",
        f.project, card.id
    );
    assert_eq!(http.get(&messages).send().unwrap().status(), 401);
    let list = || {
        http.get(&messages)
            .bearer_auth(&viewer)
            .send()
            .unwrap()
            .json::<Value>()
            .unwrap()
    };
    let msg = list();
    assert_eq!(msg.as_array().unwrap().len(), 1);
    assert_eq!(msg[0]["recipients"], json!(["reader"]));
    assert_eq!(msg[0]["sender"], "operator");
    assert_eq!(msg[0]["read_by"], json!([]));
    assert_eq!(msg[0]["channel"], "build");
    assert!(msg[0]["created_at"].is_string());
    assert!(msg[0]["reply_to"].is_null());
    let id = msg[0]["files"][0]["transfer_id"].as_str().unwrap();
    let content = format!("{url}/transfers/{id}/content");
    assert_eq!(http.get(&content).send().unwrap().status(), 401);
    let response = http.get(content).bearer_auth(&viewer).send().unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["content-disposition"],
        "attachment; filename=\"file.bin\""
    );
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(response.bytes().unwrap().as_ref(), &data);
    assert_eq!(
        http.get(format!("{url}/messages?project={other}"))
            .bearer_auth(&viewer)
            .send()
            .unwrap()
            .json::<Value>()
            .unwrap(),
        json!([])
    );
    assert!(f.tool("reader", json!({"tool":"read"})).is_ok());
    let read = list()[0]["read_by"][0].clone();
    assert_eq!(read["address"], "reader");
    assert!(read["read_at"].as_str().is_some());

    let response = http.post(format!("{url}/messages")).bearer_auth(&operator).json(&json!({
        "project": f.project, "session": session.id, "recipient": "reader", "files": [{"name":"base64.txt","data_base64":"aGVsbG8="}]
    })).send().unwrap();
    assert_eq!(response.status(), 201);
    let session_rows: Value = http
        .get(format!(
            "{url}/messages?project={}&session={}",
            f.project, session.id
        ))
        .bearer_auth(&viewer)
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(session_rows.as_array().unwrap().len(), 1);
    assert_eq!(session_rows[0]["files"][0]["name"], "base64.txt");
    assert_eq!(list().as_array().unwrap().len(), 1);
    let hidden: Value = http
        .get(format!(
            "{url}/messages?project={other}&session={}",
            session.id
        ))
        .bearer_auth(&viewer)
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(hidden, json!([]));
}

#[test]
fn sweep_keeps_referenced_blobs_and_waits_from_the_last_reference() {
    use chrono::{Duration, Utc};
    let f = Fixture::new();
    for (name, bytes) in [("unused", b"old"), ("shared", b"new")] {
        fs::write(f.work.join(name), bytes).unwrap();
    }
    let send = |name: &str| {
        f.tool(
            "writer",
            json!({"tool":"send","recipient":"reader","files":[name]}),
        )
        .unwrap()
        .as_i64()
        .unwrap()
    };
    let (first, second, _) = (send("unused"), send("shared"), send("shared"));
    let conn = rusqlite::Connection::open(f.controller.dir.join("messaging.db")).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    // No message delete route exists. Simulate retirement by a future maintenance job.
    conn.execute(
        "DELETE FROM m4_messages WHERE id IN (?1, ?2)",
        [first, second],
    )
    .unwrap();
    let store = &f.controller.messaging;
    assert_eq!(store.transfer_stats().unwrap().references, 1);
    assert_eq!(
        store
            .prune_transfers(Utc::now() + Duration::days(29))
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .prune_transfers(Utc::now() + Duration::days(31))
            .unwrap(),
        1
    );
    assert_eq!(store.transfer_stats().unwrap().blobs, 1);
    assert_eq!(
        f.tool("reader", json!({"tool":"read"}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn backup_preserves_transferred_bytes_without_treating_them_as_databases() {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let content = b"SQLite format 3\0file bytes are opaque";
    fs::write(f.work.join("data.db"), content).unwrap();
    f.tool(
        "writer",
        json!({"tool":"send","recipient":"reader","files":["data.db"]}),
    )
    .unwrap();
    let hash: String = Sha256::digest(content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/backup-state.py");
    let dest = f.dir.join("backup");
    let output = std::process::Command::new("python3")
        .arg(&script)
        .arg("create")
        .arg(&f.controller.dir)
        .arg(f.dir.join("logs"))
        .arg(&dest)
        .arg("m72")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let backup = PathBuf::from(fs::read_to_string(dest.join("latest")).unwrap().trim());
    assert_eq!(
        fs::read(backup.join("state/transfers").join(hash)).unwrap(),
        content
    );
    assert!(!backup.join("state/transfers/staging").exists());
}
