//! One isolated controller, two disposable browser sessions, no live workers.
#![cfg(target_os = "linux")]
use harness::{auth::Role, controller::Controller, server::Api};
use harness::{
    experiments::fleet::{artifacts, transport},
    fixture::DisposableRepo,
    provider_config::{AuthSource, ProviderKind, ProviderProtocol},
};
use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command, sync::Arc};

struct Verifier(std::path::PathBuf);
impl Drop for Verifier {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
#[ignore = "requires built web panel, Playwright and ENTROPY_TAILOR_PROOF"]
fn browser_workspace() {
    let web = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web");
    let proof = std::env::var_os("ENTROPY_TAILOR_PROOF").unwrap();
    let root = Controller::scratch("experiment-browser");
    let c = Arc::new(Controller::open_fixture(&root, 1).unwrap());
    let p = c.board.create_project("Loom").unwrap();
    let repo = DisposableRepo::new("m7-preview");
    repo.git_ok(&["branch", "-M", "main"]);
    repo.write("x", "a\n");
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"preview-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    repo.write("src/lib.rs", "pub const VALUE:u32=1;\n");
    repo.git_ok(&["add", "x", "Cargo.toml", "src/lib.rs"]);
    repo.git_ok(&["commit", "-qm", "fixture"]);
    c.board
        .set_project_location(
            &p.id,
            repo.root.to_str().unwrap(),
            Some("https://gitlab.example/test/loom.git"),
            Some("main"),
        )
        .unwrap();
    let card = c.board.create_card(&p.id, "RMSNorm", "", 0, &[]).unwrap();
    let password = uuid::Uuid::new_v4().to_string();
    let owner = c.auth.setup_owner("owner", &password).unwrap().unwrap();
    c.auth
        .set_password("reader", Role::Viewer, &password)
        .unwrap();
    let viewer = c.auth.authenticate("reader", &password).unwrap().unwrap();
    let call = |req| c.experiment(&owner.token, &p.id, req).unwrap();
    let (code, body) = Api::new(c.clone()).handle_with_auth(
        "PATCH",
        &format!("/api/projects/{}/settings", p.id),
        r#"{"publish_policy":"draft_pr"}"#,
        Some(&owner.token),
    );
    assert_eq!(code, 200, "{body}");
    call(json!({"op":"enable","enabled":true}));
    call(json!({"op":"create","card":card.id,"hypothesis":"Reduce single-row address arithmetic"}));
    for name in ["rowzero", "single"] {
        call(json!({"op":"variant","card":card.id,"name":name,
            "patch":format!("--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+{name}\n")}));
    }
    let import = c
        .import_experiment(&owner.token, &p.id, &card.id, Path::new(&proof))
        .unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let provider = c
        .providers
        .create_with_protocol(
            "Offline browser fixture",
            ProviderKind::Local,
            "fixture",
            Some(&format!("http://{}", server.server_addr())),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    c.pricing
        .set_override(
            &serde_json::from_value(json!({"provider_id":provider.id,
        "model_id":"fixture","input":0.0,"output":0.0,"free":true}))
            .unwrap(),
        )
        .unwrap();
    call(json!({"op":"providers","allowed":[provider.id]}));
    let queue = root.join("queue");
    fs::write(
        &queue,
        r#"#!/bin/sh
case "$1" in
acquire|wait) echo '{"status":"granted","ticket":{"id":"browser-fixture","state":"granted"}}';;
release|cancel) exit 0;;
*) exit 2;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&queue, fs::Permissions::from_mode(0o700)).unwrap();
    let worker = format!("fixture-{}", uuid::Uuid::new_v4());
    let verifier = Verifier(
        transport::controller_scratch(&root)
            .join("verifiers")
            .join(&worker),
    );
    // The worker root has mode 0700.
    std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
        .recursive(true)
        .create(verifier.0.parent().unwrap())
        .unwrap();
    let source = r#"#!/bin/sh
echo '{"valid":true,"control":false,"session_pass":true,"timings":{"target":{"ratio":0.8,"passed":true,"ranges_separated":true},"guard":{"ratio":1.0}},"guards":{"guard":{"ratio":1.0,"passed":true}}}' > "$2/report.json"
"#;
    fs::write(&verifier.0, source).unwrap();
    fs::set_permissions(&verifier.0, fs::Permissions::from_mode(0o700)).unwrap();
    c.experiment_fleet(
        &owner.token,
        json!({"op":"configure","settings":{"queue_bin":queue}}),
    )
    .unwrap();
    c.experiment_fleet(&owner.token,json!({"op":"register","project":p.id,"worker":{
        "id":worker,"kind":"local","unconfined_local":true,"binary":env!("CARGO_BIN_EXE_entropy-experiment-worker"),
        "token":"local-fixture-token-1234567","verifiers":{(worker.clone()):artifacts::sha256_hex(source.as_bytes())}}})).unwrap();
    let deadline = chrono::Utc::now().timestamp() + 300;
    call(
        json!({"op":"approve","card":card.id,"refresh_branch":"main","contract":{"baseline":repo.head(),"worker":worker,
        "workload":"offline fixture","verifier":worker,"edit_paths":["x"],"model":"fixture","tools":["measure","agent","analysis"],
        "gpu_seconds":10,"max_gpu_seconds":60,"max_attempts":6,"deadline":deadline,"model_budget_micros":100}}),
    );
    let view = call(json!({"op":"inspect","card":card.id}));
    let revision = view["experiment"]["variants"]["rowzero"]["snapshots"][0]["revision"].clone();
    call(
        json!({"op":"agent_approve","card":card.id,"variant":"rowzero","revision":revision,
        "limits":{"provider":provider.id,"scope":"none","turns":4,"deadline":deadline,"micros":50}}),
    );
    let model = std::thread::spawn(move || {
        for (i, action) in [
            json!({"op":"analysis","id":import["id"]}),
            json!({"op":"measure"}),
            json!({"op":"measure"}),
            json!({"op":"done","summary":"Two synthetic fixture sessions."}),
        ]
        .into_iter()
        .enumerate()
        {
            let mut request = server
                .recv_timeout(std::time::Duration::from_secs(300))
                .unwrap()
                .unwrap();
            let body: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
            if i == 1 {
                assert!(body["messages"].to_string().contains("confirm-02"))
            }
            request.respond(tiny_http::Response::from_string(json!({"choices":[{"message":{"content":action.to_string()},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":100,"completion_tokens":20}}).to_string())).unwrap();
        }
    });
    let panel = std::env::var_os("ENTROPY_WEB_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| web.join("../target/entropy-web"));
    let api = Arc::new(Api::new(c.clone()).with_panel(&panel).unwrap());
    let socket = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", socket.server_addr());
    std::thread::spawn(move || api.serve_bound(socket).unwrap());
    let status = Command::new("node")
        .current_dir(web)
        .arg("test/browser/run.cjs")
        .env("BASE_URL", url)
        .env("SUITES", "experiments")
        .env("ALLOW_WRITES", "1")
        .env("PROJECT_ID", &p.id)
        .env("EXPERIMENT_CARD", &card.id)
        .env("EXPERIMENT_OWNER_TOKEN", &owner.token)
        .env("EXPERIMENT_AGENT_FIXTURE", "1")
        .env("EXPERIMENT_VIEWER_TOKEN", viewer.token)
        .status()
        .unwrap();
    assert!(status.success());
    model.join().unwrap();
    let preview = call(json!({"op":"preview","card":card.id}));
    assert_eq!(preview["winner"]["revision"], revision);
    assert_eq!(preview["publication_approved"], false);
    assert!(c
        .experiment(
            &owner.token,
            &p.id,
            json!({"op":"finish","card":card.id,"preview":"stale"})
        )
        .is_err());
    let decision = call(json!({"op":"finish","card":card.id,"preview":preview["pin"]}));
    assert_eq!(decision["publication_checks"], "not_run");
    // Produce a real sealed candidate through the normal verifier. Stop at
    // review: no approval, publication intent, forge client or network call.
    use harness::agent::{InferenceRouter, ModelResponse, ScriptedModel, ToolCall};
    use harness::card_run::{run_card, CardRunPolicy};
    let verified = run_card(
        &c,
        &card.id,
        &CardRunPolicy {
            offline: true,
            inference: Some(harness::agent::ProjectPolicy::scripted()),
            router_builder: Some(Box::new(|| {
                InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
                    ModelResponse::ToolCalls(vec![ToolCall {
                        id: "edit".into(),
                        name: "attributed_edit".into(),
                        arguments: json!({"path":"x","old_string":"a","new_string":"rowzero"}),
                    }]),
                    ModelResponse::Text("Apply the tested fixture.".into()),
                ]))])
            })),
            ..CardRunPolicy::default()
        },
    )
    .unwrap();
    assert_eq!(verified.status, "review", "{verified:?}");
    let reviewed = call(json!({"op":"preview","card":card.id}));
    assert_eq!(
        reviewed["verified_candidate"], verified.checks["candidate_revision"],
        "{reviewed}"
    );
    assert!(reviewed["verified_candidate"].is_string());
    assert_eq!(reviewed["publication_approved"], false);
    assert!(c
        .experiment(&owner.token, &p.id, json!({"op":"refresh","card":card.id}))
        .is_err());
    repo.git_ok(&["commit", "--allow-empty", "-qm", "target advanced"]);
    assert_eq!(
        call(json!({"op":"preview","card":card.id}))["eligible"],
        false
    );
    let before = call(json!({"op":"inspect","card":card.id}));
    let refresh = call(json!({"op":"refresh","card":card.id}));
    let after = call(json!({"op":"inspect","card":card.id}));
    assert_eq!(refresh["baseline"], repo.head());
    assert_eq!(after["attempts"], before["attempts"]);
    assert_eq!(after["agents"], before["agents"]);
    assert_eq!(after["experiment"]["contract"]["deadline"], deadline);
    assert!(after["experiment"]["decision"].is_null());
    assert!(after["selection"]["winner"].is_null());
    assert_eq!(
        after["selection"]["needs_recheck"],
        json!(["rowzero", "single"])
    );
}
