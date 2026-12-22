use harness::{auth::Role, controller::Controller, server::Api};
use serde_json::{json, Value};
use std::sync::Arc;

#[test]
fn project_status_is_read_only_and_does_not_disclose_private_experiments() {
    let c =
        Arc::new(Controller::open_fixture(&Controller::scratch("experiment-status"), 1).unwrap());
    let project = c.board.create_project("GPU").unwrap();
    let owner = c
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    c.auth
        .set_password("viewer", Role::Viewer, "fixture-pass")
        .unwrap();
    let viewer = c
        .auth
        .authenticate("viewer", "fixture-pass")
        .unwrap()
        .unwrap();
    let api = Api::new(c.clone());
    let path = format!("/api/projects/{}/experiments", project.id);
    let get = |token: &str| {
        let (status, body) = api.handle_with_auth("GET", &path, "", Some(token));
        assert_eq!(status, 200, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()
    };
    let initial = get(&owner.token);
    assert_eq!(initial["enabled"], false);
    assert_eq!(initial["can_enable"], true);
    let hidden = get(&viewer.token);
    c.experiment(
        &owner.token,
        &project.id,
        json!({"op":"enable","enabled":true}),
    )
    .unwrap();
    assert_eq!(get(&viewer.token), hidden);
    assert_eq!(get(&owner.token)["can_approve"], true);
    c.experiment(
        &owner.token,
        &project.id,
        json!({"op":"grant","principal":viewer.principal.id,"role":"viewer"}),
    )
    .unwrap();
    let view = get(&viewer.token);
    assert_eq!(view["enabled"], true);
    assert_eq!(view["role"], "viewer");
    assert_eq!(view["can_edit"], false);
    assert_eq!(view["can_approve"], false);
}

#[cfg(target_os = "linux")]
#[test]
fn two_accounts_observe_one_worker_and_read_complete_evidence() {
    use harness::experiments::fleet::{artifacts, transport};
    use std::{fs, os::unix::fs::PermissionsExt};
    let dir = Controller::scratch("two-observers");
    let c = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let owner = c
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    c.auth
        .set_password("reader", Role::Viewer, "fixture-password")
        .unwrap();
    let reader = c
        .auth
        .authenticate("reader", "fixture-password")
        .unwrap()
        .unwrap();
    let p = c.board.create_project("Two observers").unwrap();
    let id = c
        .board
        .create_card(&p.id, "Latency", "", 0, &[])
        .unwrap()
        .id;
    let api = Api::new(c.clone());
    let path = format!("/api/projects/{}/experiments", p.id);
    let call = |token: &str, body: Value| {
        let (status, text) = api.handle_with_auth("POST", &path, &body.to_string(), Some(token));
        assert_eq!(status, 200, "{text}");
        serde_json::from_str::<Value>(&text).unwrap()
    };
    let queue = dir.join("queue");
    fs::write(
        &queue,
        r#"#!/bin/sh
case "$1" in
acquire|wait) echo '{"status":"granted","ticket":{"id":"test-lease","state":"granted"}}';;
release|cancel) exit 0;;
*) exit 2;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&queue, fs::Permissions::from_mode(0o700)).unwrap();
    let name = format!("fixture-{}", uuid::Uuid::new_v4());
    let scratch = transport::controller_scratch(&dir);
    let script = scratch.join("verifiers").join(&name);
    // The worker root has mode 0700.
    std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
        .recursive(true)
        .create(script.parent().unwrap())
        .unwrap();
    let source = r#"#!/bin/sh
set -eu
head -c 300000 /dev/zero > "$2/trace"
echo '{"valid":true,"session_pass":false}' > "$2/report.json"
"#;
    fs::write(&script, source).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    c.experiment_fleet(
        &owner.token,
        json!({"op":"configure","settings":{"queue_bin":queue}}),
    )
    .unwrap();
    c.experiment_fleet(&owner.token,json!({"op":"register","project":p.id,
        "worker":{"id":name,"kind":"local","unconfined_local":true,"token":"local-fixture-token-1234567","binary":env!("CARGO_BIN_EXE_entropy-experiment-worker"),
        "verifiers":{(name.clone()):artifacts::sha256_hex(source.as_bytes())}}})).unwrap();
    let send = |body| call(&owner.token, body);
    send(json!({"op":"enable","enabled":true}));
    send(json!({"op":"grant","principal":reader.principal.id,"role":"viewer"}));
    send(json!({"op":"create","card":id,"hypothesis":"Use fewer loads"}));
    let snapshot = send(
        json!({"op":"variant","card":id,"name":"first","patch":"--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n"}),
    );
    send(
        json!({"op":"approve","card":id,"contract":{"baseline":"a".repeat(40),"worker":name,
        "workload":"fixture","verifier":name,"edit_paths":["x"],"model":"fixture","tools":["measure"],
        "gpu_seconds":10,"max_gpu_seconds":30,"max_attempts":3,"deadline":chrono::Utc::now().timestamp()+300,"model_budget_micros":10}}),
    );
    let result = send(
        json!({"op":"run","card":id,"variant":"first","revision":snapshot["revision"],"key":"unique"}),
    );
    fs::remove_file(script).unwrap();
    let inspect = json!({"op":"inspect","card":id});
    let view = call(&reader.token, inspect.clone());
    assert_eq!(view, send(inspect));
    assert_eq!(view["attempts"][0]["result"], result);
    let handbook = send(json!({"op":"handbook","query":"LDS","target":"gfx1151"}));
    assert_eq!(
        view["attempts"][0]["contract"]["worker_pin"],
        view["experiment"]["worker_pin"]
    );
    assert_eq!(
        view["attempts"][0]["contract"]["handbook"],
        handbook["snapshot"]
    );
    let attempt = result["attempt_id"].as_str().unwrap();
    let artifact = json!({"op":"artifact","card":id,"id":attempt,"name":"trace","offset":262144});
    let tail = call(&reader.token, artifact.clone());
    assert_eq!(tail["bytes"], 300000);
    assert_eq!(tail["offset"], 262144);
    assert_eq!(tail["sha256"], artifacts::sha256_hex(&vec![0; 300000]));
    assert_eq!(
        tail["data"],
        artifacts::encode_chunk(&vec![0; 300000 - 262144])
    );
    send(json!({"op":"grant","principal":reader.principal.id,"role":"revoke"}));
    assert_eq!(
        api.handle_with_auth("POST", &path, &artifact.to_string(), Some(&reader.token))
            .0,
        403
    );
    fs::remove_dir_all(scratch.join(attempt)).unwrap();
}

/// The card inspector reads the status on every card. A 401 ends the panel
/// session, so a request without a session must get a plain disabled answer
/// while sign-in is off.
#[test]
fn status_with_sign_in_off_is_disabled_and_writes_stay_refused() {
    let c = Arc::new(
        Controller::open_fixture(&Controller::scratch("experiment-anonymous"), 1).unwrap(),
    );
    let project = c.board.create_project("GPU").unwrap();
    let api = Api::new(c.clone());
    let path = format!("/api/projects/{}/experiments", project.id);
    let (status, body) = api.handle("GET", &path, "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"enabled":false,"role":null,"can_enable":false,"can_edit":false,"can_approve":false})
    );
    let enable = json!({"op":"enable","enabled":true}).to_string();
    assert_eq!(api.handle("POST", &path, &enable).0, 401);
    c.auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    c.auth.set_required(true).unwrap();
    assert_eq!(api.handle("GET", &path, "").0, 401);
}

#[test]
fn account_links_are_owner_issued_and_single_use() {
    let api = Api::new(Arc::new(
        Controller::open_fixture(&Controller::scratch("experiment-invites"), 1).unwrap(),
    ));
    let owner = api
        .controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let request = json!({"name":"member","role":"operator","reset":false}).to_string();
    let path = "/api/auth/links";
    assert_eq!(api.handle("POST", path, &request).0, 401);
    let (code, body) = api.handle_with_auth("POST", path, &request, Some(&owner.token));
    assert_eq!(code, 200);
    let link = serde_json::from_str::<Value>(&body).unwrap()["link"].clone();
    let redeem = json!({"link":link,"password":"fixture-password"}).to_string();
    assert_eq!(api.handle("POST", "/api/auth/redeem", &redeem).0, 200);
    assert_ne!(api.handle("POST", "/api/auth/redeem", &redeem).0, 200);
    let session = api
        .controller
        .auth
        .authenticate("member", "fixture-password")
        .unwrap()
        .unwrap();
    assert_eq!(session.principal.role, Role::Operator);
    assert_eq!(
        api.handle_with_auth("POST", path, &request, Some(&session.token))
            .0,
        403
    );
}

#[test]
#[ignore = "requires the standalone proof directory in ENTROPY_TAILOR_PROOF"]
fn replay_the_standalone_proof_without_executing_it() {
    let bundle = std::path::PathBuf::from(std::env::var_os("ENTROPY_TAILOR_PROOF").unwrap());
    let dir = Controller::scratch("experiment-import");
    let c = Controller::open_fixture(&dir, 1).unwrap();
    let p = c.board.create_project("Proof import").unwrap();
    let card = c.board.create_card(&p.id, "Row zero", "", 0, &[]).unwrap();
    let owner = c
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    let call = |req| c.experiment(&owner.token, &p.id, req).unwrap();
    call(json!({"op":"enable","enabled":true}));
    call(
        json!({"op":"create","card":card.id,"hypothesis":"Eliminate single-row address arithmetic"}),
    );
    let report = c
        .import_experiment(&owner.token, &p.id, &card.id, &bundle)
        .unwrap();
    assert_eq!(report["attempts"].as_array().unwrap().len(), 7);
    let id = report["id"].as_str().unwrap();
    let replay = json!({"op":"replay","card":card.id,"id":id});
    let before = call(replay.clone());
    let data = call(json!({"op":"analysis","card":card.id,"id":id}));
    assert_eq!(data["replay_only"], true);
    assert_eq!(data["runs"].as_array().unwrap().len(), 7);
    let confirm = data["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "confirm-02")
        .unwrap();
    let target = confirm["dispatches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["kind"] == "target")
        .unwrap();
    assert!(target["host"]["ratio"].as_f64().unwrap() < 0.97);
    assert!(target["device"].is_null() && target["logits"].is_null());
    assert!(target["telemetry"].is_null() || target["telemetry"] == json!([]));
    let other = c.board.create_card(&p.id, "Other", "", 0, &[]).unwrap();
    call(json!({"op":"create","card":other.id,"hypothesis":"unrelated"}));
    assert!(c
        .experiment(
            &owner.token,
            &p.id,
            json!({"op":"analysis","card":other.id,"id":id})
        )
        .is_err());
    let inspect = call(json!({"op":"inspect","card":card.id}));
    assert_eq!(inspect["attempts"], json!([]));
    assert_eq!(inspect["experiment"]["imports"], json!([id]));
    assert_eq!(inspect["experiment"]["variants"], json!({}));
    call(json!({"op":"archive","card":card.id,"id":id}));
    let after = call(replay);
    assert_eq!(before["attempts"], after["attempts"]);
}

#[test]
fn a_stale_session_cannot_run_or_reconfigure_an_approved_contract() {
    let dir = Controller::scratch("experiment-approval");
    let c = Controller::open_fixture(&dir, 1).unwrap();
    let p = c.board.create_project("Kernels").unwrap();
    let owner = c
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    let id = c
        .board
        .create_card(&p.id, "RMSNorm", "", 0, &[])
        .unwrap()
        .id;
    let api = Api::new(Arc::new(c));
    let call = |body: Value| {
        api.handle_with_auth(
            "POST",
            &format!("/api/projects/{}/experiments", p.id),
            &body.to_string(),
            Some(&owner.token),
        )
    };
    assert_eq!(call(json!({"op":"enable","enabled":true})).0, 200);
    assert_eq!(
        call(json!({"op":"create","card":id,"hypothesis":"Reduce latency"})).0,
        200
    );
    assert_ne!(
        call(json!({"op":"approve","card":id,"contract":{"worker":"untrusted"}})).0,
        200
    );
    assert_ne!(
        call(json!({"op":"run","card":id,"variant":"any","worker":"untrusted"})).0,
        200
    );
    api.controller.auth.revoke(&owner.token).unwrap();
    assert_ne!(call(json!({"op":"enable","enabled":false})).0, 200);
}

#[test]
fn opt_in_and_variant_boundaries_survive_restart() {
    let dir = Controller::scratch("experiments");
    let c = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let p = c.board.create_project("Kernels").unwrap();
    let card = c.board.create_card(&p.id, "RMSNorm", "", 0, &[]).unwrap();
    let owner = c
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    c.auth
        .set_password("editor", Role::Operator, "editor-password")
        .unwrap();
    let editor = c
        .auth
        .authenticate("editor", "editor-password")
        .unwrap()
        .unwrap();
    let api = Api::new(c.clone());
    let path = format!("/api/projects/{}/experiments", p.id);
    let call = |token: &str, req: Value| {
        api.handle_with_auth("POST", &path, &req.to_string(), Some(token))
    };
    let create = json!({"op":"create","card":card.id,"hypothesis":"Remove address additions"});
    assert_ne!(call(&owner.token, create.clone()).0, 200);
    let enable = json!({"op":"enable","enabled":true});
    assert_eq!(call(&editor.token, enable.clone()).0, 403);
    assert_eq!(call(&owner.token, enable).0, 200);
    assert_eq!(call(&owner.token, create.clone()).0, 200);
    assert!(
        c.board
            .events(&card.id)
            .unwrap()
            .iter()
            .all(|e| !e.detail.contains("Remove address additions")),
        "private hypothesis leaked into the shared event stream"
    );
    assert_ne!(call(&owner.token, create).0, 200);
    let inspect = json!({"op":"inspect","card":card.id});
    assert_eq!(call(&editor.token, inspect.clone()).0, 403);
    assert_eq!(
        call(
            &owner.token,
            json!({"op":"grant","principal":editor.principal.id,"role":"contributor"})
        )
        .0,
        200
    );
    let variant = json!({"op":"variant","card":card.id,"name":"rowzero","patch":"--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+first\n"});
    let (status, response) = call(&editor.token, variant.clone());
    assert_eq!(status, 200);
    let revision = serde_json::from_str::<Value>(&response).unwrap()["revision"].clone();
    assert_ne!(call(&editor.token, variant.clone()).0, 200);
    assert_eq!(
        call(
            &editor.token,
            json!({"op":"variant","card":card.id,"name":"rowzero","parent":revision,"patch":"--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+next\n"})
        )
        .0,
        200
    );
    assert_eq!(call(&owner.token, variant).0, 403);
    let saved = call(&owner.token, inspect.clone());
    assert_eq!(saved.0, 200);
    let snapshot = serde_json::from_str::<Value>(&saved.1).unwrap();
    assert_eq!(
        snapshot["experiment"]["variants"]["rowzero"]["snapshots"][0]["patch"],
        "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+first\n"
    );
    assert_eq!(
        snapshot["experiment"]["variants"]["rowzero"]["snapshots"][1]["patch"],
        "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+next\n"
    );
    assert_eq!(saved, call(&editor.token, inspect.clone()));
    drop(api);
    drop(c);
    let api = Api::new(Arc::new(Controller::open_fixture(&dir, 1).unwrap()));
    assert_eq!(
        saved,
        api.handle_with_auth("POST", &path, &inspect.to_string(), Some(&owner.token))
    );
    api.controller.auth.revoke(&editor.token).unwrap();
    assert_ne!(
        api.handle_with_auth("POST", &path, &inspect.to_string(), Some(&editor.token))
            .0,
        200
    );
}

struct Lab {
    c: Arc<Controller>,
    api: Api,
    project: String,
    card: String,
    owner: String,
}

impl Lab {
    fn new(name: &str) -> Self {
        let c = Arc::new(Controller::open_fixture(&Controller::scratch(name), 1).unwrap());
        let project = c.board.create_project("GPU").unwrap().id;
        let card = c
            .board
            .create_card(&project, "Kernel", "", 0, &[])
            .unwrap()
            .id;
        let owner = c
            .auth
            .setup_owner("owner", "fixture-pass")
            .unwrap()
            .unwrap()
            .token;
        c.auth.set_required(true).unwrap();
        Self {
            api: Api::new(c.clone()),
            c,
            project,
            card,
            owner,
        }
    }

    fn post(&self, token: &str, request: Value) -> (u16, String) {
        self.api.handle_with_auth(
            "POST",
            &format!("/api/projects/{}/experiments", self.project),
            &request.to_string(),
            Some(token),
        )
    }

    fn ok(&self, request: Value) -> Value {
        let (status, body) = self.post(&self.owner, request);
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    fn member(&self, name: &str, role: Role, grant: Option<&str>) -> String {
        self.c
            .auth
            .set_password(name, role, "fixture-pass")
            .unwrap();
        let session = self
            .c
            .auth
            .authenticate(name, "fixture-pass")
            .unwrap()
            .unwrap();
        if let Some(grant) = grant {
            self.ok(json!({"op":"grant","principal":session.principal.id,"role":grant}));
        }
        session.token
    }

    fn start(name: &str) -> Self {
        let lab = Self::new(name);
        lab.ok(json!({"op":"enable","enabled":true}));
        lab.ok(json!({"op":"create","card":lab.card,"hypothesis":"Faster"}));
        lab
    }
}

fn patch(body: &str) -> String {
    format!("--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+{body}\n")
}

#[test]
fn the_record_cannot_grow_without_limit() {
    let lab = Lab::start("experiment-caps");
    let viewer = lab.member("viewer", Role::Operator, Some("viewer"));
    let comment = |text: String| json!({"op":"comment","card":lab.card,"text":text});
    assert_eq!(lab.post(&viewer, comment("hi".into())).0, 403);
    assert_eq!(lab.post(&lab.owner, comment("c".repeat(4097))).0, 400);
    for _ in 0..200 {
        lab.ok(comment("ok".into()));
    }
    assert_eq!(lab.post(&lab.owner, comment("one more".into())).0, 400);
    let variant = |name: &str, parent: Value, patch: String| {
        lab.post(
            &lab.owner,
            json!({"op":"variant","card":lab.card,"name":name,"parent":parent,"patch":patch}),
        )
    };
    assert_eq!(
        variant("big", Value::Null, patch(&"b".repeat(256 * 1024))).0,
        400
    );
    let mut parent = Value::Null;
    for n in 0..32 {
        let (status, body) = variant("deep", parent, patch(&n.to_string()));
        assert_eq!(status, 200, "{body}");
        parent = serde_json::from_str::<Value>(&body).unwrap()["revision"].clone();
    }
    assert_eq!(variant("deep", parent, patch("last")).0, 400);
    for n in 1..16 {
        assert_eq!(variant(&format!("v{n}"), Value::Null, patch("y")).0, 200);
    }
    assert_eq!(variant("v16", Value::Null, patch("y")).0, 400);
}

#[test]
fn a_variant_cannot_carry_a_path_outside_the_patch_parser() {
    let lab = Lab::start("experiment-scope");
    for hidden in [
        "diff --git a/y b/y\nnew file mode 100644\n",
        "diff --git a/y b/y\nnew file mode 100644\nGIT binary patch\nliteral 1\nAc$\n",
    ] {
        let (status, body) = lab.post(
            &lab.owner,
            json!({"op":"variant","card":lab.card,"name":"one","patch":format!("{}{hidden}", patch("b"))}),
        );
        assert_eq!(status, 400, "{body}");
    }
}

#[test]
fn a_caller_without_a_grant_cannot_tell_whether_experiments_are_on() {
    let lab = Lab::new("experiment-hidden");
    let outsider = lab.member("outsider", Role::Admin, None);
    let ask = || lab.post(&outsider, json!({"op":"inspect","card":lab.card}));
    let off = ask();
    lab.ok(json!({"op":"enable","enabled":true}));
    assert_eq!(ask(), off);
    assert_eq!(off.0, 403);
}

#[test]
fn a_project_owner_can_detach_a_hypothesis() {
    let lab = Lab::start("experiment-detach");
    let member = lab.member("member", Role::Operator, Some("contributor"));
    let detach = json!({"op":"detach","card":lab.card});
    assert_eq!(lab.post(&member, detach.clone()).0, 403);
    lab.ok(detach);
    let (status, body) = lab.post(&lab.owner, json!({"op":"inspect","card":lab.card}));
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Missing hypothesis"), "{body}");
}

#[test]
fn account_links_can_be_listed_and_revoked() {
    let lab = Lab::new("experiment-links");
    let call = |method: &str, path: &str, body: &str, token: &str| {
        lab.api.handle_with_auth(method, path, body, Some(token))
    };
    let issue = json!({"name":"member","role":"operator","reset":false}).to_string();
    let (status, body) = call("POST", "/api/auth/links", &issue, &lab.owner);
    assert_eq!(status, 200, "{body}");
    let link = serde_json::from_str::<Value>(&body).unwrap()["link"]
        .as_str()
        .unwrap()
        .to_string();
    let secret = link.split_once('.').unwrap().1;
    let admin = lab.member("admin", Role::Admin, None);
    assert_eq!(call("GET", "/api/auth/links", "", &admin).0, 403);
    let (status, body) = call("GET", "/api/auth/links", "", &lab.owner);
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains(secret) && !body.contains("hash"), "{body}");
    let listed = serde_json::from_str::<Value>(&body).unwrap();
    assert_eq!(listed[0]["name"], "member");
    assert_eq!(listed[0]["kind"], "invite");
    let path = format!("/api/auth/links/{}", listed[0]["id"].as_str().unwrap());
    assert_eq!(call("DELETE", &path, "", &admin).0, 403);
    assert_eq!(call("DELETE", &path, "", &lab.owner).0, 200);
    assert_eq!(call("DELETE", &path, "", &lab.owner).0, 404);
    let redeem = json!({"link":link,"password":"fixture-password"}).to_string();
    assert_ne!(lab.api.handle("POST", "/api/auth/redeem", &redeem).0, 200);
    let journal = rusqlite::Connection::open(lab.c.dir.join("journal.db")).unwrap();
    let tools: Vec<String> = journal
        .prepare("SELECT tool FROM intents WHERE card_id='account-links' ORDER BY rowid")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(tools, ["auth.link.issue", "auth.link.revoke"]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_local_worker_needs_the_owner_acknowledgement() {
    let lab = Lab::start("experiment-local");
    let spec = |acknowledged: bool| {
        let mut worker = json!({"id":"w1","kind":"local","queue":"none","token":"local-fixture-token-1234567",
            "binary":env!("CARGO_BIN_EXE_entropy-experiment-worker"),
            "verifiers":{"loom":"a".repeat(64)}});
        if acknowledged {
            worker["unconfined_local"] = json!(true);
        }
        json!({"op":"register","project":lab.project,"worker":worker})
    };
    let error = lab.c.experiment_fleet(&lab.owner, spec(false)).unwrap_err();
    assert!(error.contains("outside the sandbox"), "{error}");
    let view = lab.c.experiment_fleet(&lab.owner, spec(true)).unwrap();
    assert_eq!(view["unconfined_local"], true);
    let listed = lab
        .c
        .experiment_fleet(&lab.owner, json!({"op":"list"}))
        .unwrap();
    assert_eq!(listed[0]["unconfined_local"], true);
    let detail: String = lab
        .c
        .board
        .conn_for_events()
        .unwrap()
        .query_row(
            "SELECT detail FROM experiment_audit WHERE action='register'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(detail.contains("\"unconfined_local\":true"), "{detail}");
    // A record from before the acknowledgement does not start.
    let path = lab.c.dir.join("experiments/fleet/workers.json");
    let mut workers: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    workers["w1"]
        .as_object_mut()
        .unwrap()
        .remove("unconfined_local");
    std::fs::write(&path, workers.to_string()).unwrap();
    let contract = json!({"baseline":"b".repeat(40),"worker":"w1","workload":"w","verifier":"loom",
        "edit_paths":["x"],"model":"fixture","tools":["measure"],"gpu_seconds":10,
        "max_gpu_seconds":60,"max_attempts":4,
        "deadline":chrono::Utc::now().timestamp()+600,"model_budget_micros":1});
    lab.ok(json!({"op":"approve","card":lab.card,"contract":contract}));
    let saved = lab.ok(json!({"op":"variant","card":lab.card,"name":"one","patch":patch("b")}));
    let (status, body) = lab.post(
        &lab.owner,
        json!({"op":"run","card":lab.card,"variant":"one","revision":saved["revision"],"key":"k"}),
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("register it again"), "{body}");
    let inspect = lab.ok(json!({"op":"inspect","card":lab.card}));
    assert_eq!(inspect["attempts"], json!([]));
}
