use harness::{auth::Role, controller::Controller};
use serde_json::json;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(target_os = "linux")]
fn fixture() -> (
    Controller,
    tiny_http::Server,
    String,
    String,
    String,
    serde_json::Value,
) {
    use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let c = Controller::open_fixture(&Controller::scratch("agent-loop"), 1).unwrap();
    let p = c.board.create_project("Agent test").unwrap();
    let card = c.board.create_card(&p.id, "Kernel", "", 0, &[]).unwrap().id;
    let owner = c
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let provider = c
        .providers
        .create_with_protocol(
            "Test local",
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
    let send = |op| c.experiment(&owner.token, &p.id, op);
    send(json!({"op":"enable","enabled":true})).unwrap();
    send(json!({"op":"providers","allowed":[provider.id]})).unwrap();
    c.experiment_fleet(
        &owner.token,
        json!({"op":"register","project":p.id,"worker":{
        "id":"fixture","kind":"local","queue":"none","unconfined_local":true,"binary":env!("CARGO_BIN_EXE_entropy-experiment-worker"),
        "token":"local-fixture-token-1234567","verifiers":{"loom":"b".repeat(64)}}}),
    )
    .unwrap();
    send(json!({"op":"create","card":card,"hypothesis":"Remove a load"})).unwrap();
    let variant=send(json!({"op":"variant","card":card,"name":"first","patch":"--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n"})).unwrap();
    let deadline = chrono::Utc::now().timestamp() + 300;
    send(json!({"op":"approve","card":card,"contract":{"baseline":"a".repeat(40),"worker":"fixture",
        "workload":"fixture","verifier":"loom","edit_paths":["x"],"model":"fixture","tools":["measure","agent","handbook"],
        "gpu_seconds":10,"max_gpu_seconds":30,"max_attempts":3,"deadline":deadline,"model_budget_micros":100}})).unwrap();
    let approve = json!({"op":"agent_approve","card":card,"variant":"first","revision":variant["revision"],
        "limits":{"provider":provider.id,"scope":"none","turns":3,"deadline":deadline,"micros":50}});
    (c, server, p.id, owner.token, card, approve)
}

#[cfg(target_os = "linux")]
#[test]
fn live_bridge_binds_login_and_reserves_an_unmetered_cap() {
    // Use a separate process so the controller's external key never affects another test.
    if std::env::var_os("ENTROPY_BRIDGE_KEY_FIXTURE").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "live_bridge_binds_login_and_reserves_an_unmetered_cap",
                "--nocapture",
            ])
            .env("ENTROPY_BRIDGE_KEY_FIXTURE", "1")
            .env("ENTROPY_SECRET_KEY", "5a".repeat(32))
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    let (c, server, project, token, card, mut approval) = fixture();
    let send = |op| c.experiment(&token, &project, op);
    let provider = approval["limits"]["provider"].clone();
    let socket = UnixListener::bind(c.dir.join("bridge.sock")).unwrap();
    for (scope, policy) in [
        ("personal", "flat_rate_no_overage"),
        ("project", "hard_cap"),
    ] {
        let set = |value: &str| {
            send(json!({"op":"credential","purpose":"bridge","scope":scope,"provider":provider,"value":value})).unwrap()
        };
        let secret = format!("{scope}-only-credential");
        set(&secret);
        let account = || {
            send(json!({"op":"providers_view"})).unwrap()["providers"][0]["credentials_info"][scope]
                ["account"]
                .clone()
        };
        let first = account();
        assert!(first.is_string(), "missing opaque bridge account");
        approval["limits"]["scope"] = json!(scope);
        for rejected in [
            json!({"protocol":"codex","account":first}),
            json!({"protocol":"codex","account":first,"policy":"estimate"}),
            json!({"protocol":"codex","account":first,"registration":"other","policy":policy}),
            json!({"protocol":"acp","account":"0".repeat(64),"policy":policy}),
        ] {
            approval["limits"]["bridge"] = rejected;
            assert!(send(approval.clone()).is_err());
        }
        approval["limits"]["bridge"] = json!({"protocol":"codex","account":first,"policy":policy});
        let stale = send(approval.clone()).unwrap();
        set(&secret);
        let start = |id: &serde_json::Value| send(json!({"op":"agent_start","card":card,"id":id}));
        assert!(start(&stale["id"]).is_err());
        let view = send(json!({"op":"inspect","card":card})).unwrap();
        assert_eq!(
            view["agents"].as_array().unwrap().last().unwrap()["state"],
            "cancelled"
        );
        let pin = account();
        assert_ne!(first, pin);
        approval["limits"]["bridge"]["account"] = pin.clone();
        let task = send(approval.clone()).unwrap();
        let result = std::thread::scope(|s| {
            let listener=s.spawn(||{
                socket.set_nonblocking(true).unwrap();
                let until=std::time::Instant::now()+TEST_WAIT;
                let mut stream=loop{
                    if let Ok((conn,_))=socket.accept(){break conn}
                    assert!(std::time::Instant::now()<until,"controller did not open the bridge");
                    std::thread::sleep(std::time::Duration::from_millis(10));
                };
                stream.set_read_timeout(Some(TEST_WAIT)).unwrap();
                let mut lines=BufReader::new(stream.try_clone().unwrap()).lines();
                let open:serde_json::Value=serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
                assert_eq!(open["credential"],secret);
                let request=&open["request"];
                assert_eq!(request["account"],pin);
                assert_eq!(request["task"],task["id"]);
                assert_eq!(request["policy"],policy);
                assert_eq!(request["limit_micros"],if scope=="personal"{0}else{50});
                writeln!(stream,"{}",json!({"accepted":true,"request":request,"enforcement":policy})).unwrap();
                for line in lines {
                    let line=line.unwrap();
                    assert!(!line.contains(&secret));
                    let r:serde_json::Value=serde_json::from_str(&line).unwrap();
                    if r.get("id").is_none(){continue}
                    let reply=match r["method"].as_str().unwrap(){
                        "initialize"=>json!({"userAgent":"fixture"}),
                        "model/list"=>json!({"data":[{"id":"fixture","model":"fixture"}]}),
                        "thread/start"=>json!({"thread":{"id":"t"},"model":"fixture"}),
                        "turn/start"=>json!({"turn":{"id":"v","status":"inProgress"}}),
                        other=>panic!("{other}")
                    };
                    writeln!(stream,"{}",json!({"id":r["id"],"result":reply})).unwrap();
                    if r["method"]=="turn/start"{
                        writeln!(stream,"{}",json!({"method":"item/completed","params":{"threadId":"t","turnId":"v","item":{"id":"msg","type":"agentMessage","text":"{\"op\":\"done\",\"summary\":\"ok\"}"}}})).unwrap();
                        writeln!(stream,"{}",json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"v","status":"completed"}}})).unwrap();
                        break
                    }
                }
            });
            let result = start(&task["id"]).unwrap();
            listener.join().unwrap();
            result
        });
        assert_eq!(result["state"], "completed", "{result}");
        assert_eq!(result["cost_status"], "unavailable");
        assert_eq!(
            result["reserved_or_spent_micros"],
            if scope == "personal" { 0 } else { 50 }
        );
        assert!(!send(json!({"op":"inspect","card":card}))
            .unwrap()
            .to_string()
            .contains(&secret));
        assert!(server.try_recv().unwrap().is_none());
    }
    // Credential rotation and every denied selection above must leave the
    // original cap intact. A second paid task cannot spend those funds.
    approval["limits"]["micros"] = json!(51);
    let next = send(approval).unwrap();
    let error = send(json!({"op":"agent_start","card":card,"id":next["id"]})).unwrap_err();
    assert!(error.contains("shared budget"), "{error}");
    let view = send(json!({"op":"inspect","card":card})).unwrap();
    assert!(view["agents"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["cost_status"] == "unavailable"));
}

#[cfg(target_os = "linux")]
#[test]
fn scoped_agent_edits_only_the_private_variant_and_tests_it() {
    let (c, server, project, token, card, mut approval) = fixture();
    let repo = Controller::scratch("agent-source");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q"]);
    std::fs::write(repo.join("x"), "a\nmiddle\nlast\n").unwrap();
    git(&["add", "x"]);
    git(&["commit", "-qm", "test: seed fixture"]);
    c.board
        .set_project_location(&project, repo.to_str().unwrap(), None, None)
        .unwrap();
    let send = |op| c.experiment(&token, &project, op);
    let mut contract =
        send(json!({"op":"inspect","card":card})).unwrap()["experiment"]["contract"].clone();
    contract["tools"] = json!(["agent", "measure", "edit", "test", "shell", "internet"]);
    let mut settings = c.board.project_settings(&project).unwrap();
    settings.sandbox.network = harness::sandbox::Network::Host;
    c.board.set_project_settings(&project, &settings).unwrap();
    approval["limits"]["turns"] = json!(4);
    approval["limits"]["acknowledge_open_egress"] = json!(true);
    contract["baseline"] = json!(git(&["rev-parse", "HEAD"]));
    send(json!({"op":"approve","card":card,"contract":contract})).unwrap();
    approval["limits"]["commands"] = json!({"test":["grep","-x","c","x"]});
    let task = send(approval).unwrap();
    let model = std::thread::spawn(move || {
        for action in [
            json!({"op":"edit","path":"x","body":"a\nc\nlast\n"}),
            json!({"op":"test"}),
            json!({"op":"shell","command":"test ! -e /dev/kfd && test ! -e .git && grep -x c x"}),
            json!({"op":"done","summary":"tested"}),
        ] {
            let mut req = server.recv_timeout(TEST_WAIT).unwrap().unwrap();
            let body: serde_json::Value = serde_json::from_reader(req.as_reader()).unwrap();
            if action["op"] == "done" {
                let data: serde_json::Value =
                    serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
                assert_eq!(data["observations"][1]["result"]["exit"], 0);
                assert_eq!(data["observations"][1]["result"]["internet"], false);
                assert_eq!(data["observations"][2]["result"]["exit"], 0);
                assert_eq!(data["observations"][2]["result"]["internet"], true);
            }
            req.respond(tiny_http::Response::from_string(json!({"choices":[{"message":{"content":action.to_string()},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":100,"completion_tokens":20}}).to_string())).unwrap();
        }
    });
    let result = send(json!({"op":"agent_start","card":card,"id":task["id"]})).unwrap();
    assert_eq!(result["state"], "completed", "{result}");
    model.join().unwrap();
    let view = send(json!({"op":"inspect","card":card})).unwrap();
    let snapshots = view["experiment"]["variants"]["first"]["snapshots"]
        .as_array()
        .unwrap();
    assert_eq!(snapshots.len(), 2);
    assert_eq!(
        snapshots[1]["patch"],
        "--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@\n a\n-middle\n+c\n last\n"
    );
    assert_eq!(result["result"]["revision"], snapshots[1]["revision"]);
    assert_eq!(git(&["status", "--porcelain"]), "");
    std::fs::remove_dir_all(repo).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn both_bridges_use_the_approved_isolated_registration() {
    let (c, _server, project, token, card, mut approval) = fixture();
    let send = |op| c.experiment(&token, &project, op);
    let codex = r#"import os,json,sys
assert not os.environ.get("ENTROPY_SECRET_KEY")
assert not os.path.exists("/home/quaternion") and not os.path.exists("/dev/kfd")
def send(v): print(json.dumps(v),flush=True)
for line in sys.stdin:
 r=json.loads(line)
 if "id" not in r: continue
 method=r["method"]
 v={"initialize":{"userAgent":"fixture"},"model/list":{"data":[{"id":"fixture","model":"fixture"}]},"thread/start":{"thread":{"id":"t"},"model":"fixture"},"turn/start":{"turn":{"id":"v","status":"inProgress"}}}[method]
 send({"id":r["id"],"result":v})
 if method=="turn/start":
  send({"method":"item/completed","params":{"threadId":"t","turnId":"v","item":{"id":"msg","type":"agentMessage","text":json.dumps({"op":"done","summary":"isolated answer"})}}})
  send({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"v","status":"completed"}}})
"#;
    let acp = r#"import os,json,sys
assert not os.environ.get("ENTROPY_SECRET_KEY") and not os.path.exists("/dev/kfd")
def send(v): print(json.dumps({"jsonrpc":"2.0",**v}),flush=True)
for line in sys.stdin:
 r=json.loads(line)
 if "id" not in r: continue
 method=r["method"]
 if method=="session/prompt":
  send({"method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":json.dumps({"op":"done","summary":"isolated answer"})}}}})
 v={"initialize":{"protocolVersion":1,"agentCapabilities":{},"authMethods":[]},"session/new":{"sessionId":"s","models":{"currentModelId":"fixture","availableModels":[{"modelId":"fixture","name":"Fixture"}]}},"session/set_model":{"models":{"currentModelId":"fixture"}},"session/prompt":{"stopReason":"end_turn"}}[method]
 send({"id":r["id"],"result":v})
"#;
    for (protocol, program) in [("codex", codex), ("acp", acp)] {
        let registration = format!("{protocol}-test");
        c.acp_agents
            .put(&harness::acp_client::AcpAgentRecord {
                name: registration.clone(),
                command: "/usr/bin/python3".into(),
                args: vec!["-c".into(), program.into()],
                env_names: vec![],
            })
            .unwrap();
        approval["limits"]["bridge"] = json!({"protocol":protocol,"registration":registration});
        let task = send(approval.clone()).unwrap();
        let result = send(json!({"op":"agent_start","card":card,"id":task["id"]})).unwrap();
        assert_eq!(result["state"], "completed", "{result}");
        assert_eq!(result["result"]["summary"], "isolated answer");
        assert!(_server.try_recv().unwrap().is_none());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn shell_approvals_require_project_network_permission_and_explicit_egress_consent() {
    let (c, _server, project, token, card, mut approval) = fixture();
    let send = |op| c.experiment(&token, &project, op);
    let mut contract =
        send(json!({"op":"inspect","card":card})).unwrap()["experiment"]["contract"].clone();
    contract["tools"] = json!(["agent", "measure", "shell", "internet"]);
    send(json!({"op":"approve","card":card,"contract":contract})).unwrap();
    assert!(send(approval.clone()).unwrap_err().contains("egress"));
    approval["limits"]["acknowledge_open_egress"] = json!(true);
    assert!(send(approval).unwrap_err().contains("network"));
}

#[cfg(target_os = "linux")]
#[test]
fn an_offline_project_cannot_approve_a_remote_shell() {
    let (c, _server, project, token, card, approval) = fixture();
    let send = |op| c.experiment(&token, &project, op);
    let mut contract =
        send(json!({"op":"inspect","card":card})).unwrap()["experiment"]["contract"].clone();
    contract["tools"] = json!(["agent", "measure", "host_shell"]);
    send(json!({"op":"approve","card":card,"contract":contract})).unwrap();
    let mut settings = c.board.project_settings(&project).unwrap();
    settings.offline = true;
    c.board.set_project_settings(&project, &settings).unwrap();
    assert!(send(approval).unwrap_err().contains("network"));
}

#[cfg(target_os = "linux")]
#[test]
fn disconnected_agent_retains_its_budget_and_cannot_replay() {
    let (c, server, project, token, card, approval) = fixture();
    let send = |op| c.experiment(&token, &project, op);
    let task = send(approval.clone()).unwrap();
    let start = json!({"op":"agent_start","card":card,"id":task["id"]});
    let listener = std::thread::spawn(move || {
        let req = server
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap()
            .unwrap();
        req.respond(tiny_http::Response::from_string("private failure").with_status_code(503))
            .unwrap();
        server
    });
    let result = send(start.clone()).unwrap();
    assert_eq!(result["state"], "unknown");
    assert_eq!(result["reserved_or_spent_micros"], 50);
    assert!(!result.to_string().contains("private failure"));
    assert!(send(start.clone()).is_err());
    assert!(send(approval.clone()).is_err());
    send(json!({"op":"agent_reconcile","card":card,"id":task["id"],"evidence":"Provider confirms the request ended."})).unwrap();
    assert!(send(start).is_err());
    let mut large = approval;
    large["limits"]["micros"] = json!(51);
    let next = send(large).unwrap();
    assert!(
        send(json!({"op":"agent_start","card":card,"id":next["id"]}))
            .unwrap_err()
            .contains("shared budget")
    );
    assert!(listener.join().unwrap().try_recv().unwrap().is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn an_approved_task_gets_one_agent_and_cannot_publish() {
    use tiny_http::Response;
    let (c, server, project, token, card, approve) = fixture();
    let send = |op| c.experiment(&token, &project, op);
    let task = send(approve.clone()).unwrap();
    assert!(send(approve.clone()).is_err());
    let model = std::thread::spawn(move || {
        let mut first = None;
        for answer in [
            json!({"op":"handbook","target":"gfx1151","query":"LDS"}),
            json!({"op":"publish"}),
        ] {
            let mut req = server
                .recv_timeout(std::time::Duration::from_secs(60))
                .unwrap()
                .unwrap();
            let body: serde_json::Value = serde_json::from_reader(req.as_reader()).unwrap();
            assert_eq!(body["model"], "fixture");
            assert!(body.get("tools").is_none());
            let system = body["messages"][0].clone();
            if let Some(previous) = first.take() {
                assert_eq!(previous, system);
                assert!(body["messages"].to_string().contains("revision"));
                assert!(body["messages"].to_string().contains("source"));
            } else {
                first = Some(system)
            }
            req.respond(Response::from_string(json!({"choices":[{"message":{"content":answer.to_string()},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":100,"completion_tokens":20}}).to_string())).unwrap();
        }
    });
    let start = json!({"op":"agent_start","card":card,"id":task["id"]});
    let result = send(start.clone()).unwrap();
    assert_eq!(result["state"], "failed", "{result}");
    assert!(send(start).is_err());
    model.join().unwrap();
    let view = send(json!({"op":"inspect","card":card})).unwrap();
    assert_eq!(view["agents"][0]["turns"], 2);
    assert_eq!(view["agents"][0]["state"], "failed");
    assert_eq!(view["attempts"], json!([]));
    assert_eq!(view["speedup"], "not_run");
    let revoked = send(approve).unwrap();
    assert!(send(
        json!({"op":"host_policy","account":"lab","worker":"fixture","max_duration_sec":60})
    )
    .is_err());
    assert!(
        send(
            json!({"op":"host_grant","account":"lab","worker":"fixture","task":revoked["id"],
        "card":card,"principal":task["actor"],"duration_sec":20})
        )
        .is_err(),
        "a local worker cannot inherit a host login"
    );
    send(json!({"op":"providers","allowed":[]})).unwrap();
    send(json!({"op":"providers","allowed":[task["limits"]["provider"]]})).unwrap();
    let next = send(json!({"op":"inspect","card":card})).unwrap();
    assert_eq!(next["agents"][1]["id"], revoked["id"]);
    assert_eq!(next["agents"][1]["state"], "cancelled");
}

#[test]
fn contributor_cannot_change_the_managed_provider_boundary() {
    let c = Controller::open_fixture(&Controller::scratch("provider-boundary"), 1).unwrap();
    let p = c.board.create_project("Kernel agents").unwrap();
    let owner = c
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    c.auth
        .set_password("author", Role::Operator, "fixture-password")
        .unwrap();
    let author = c
        .auth
        .authenticate("author", "fixture-password")
        .unwrap()
        .unwrap();
    let manage = |request| c.experiment(&owner.token, &p.id, request);
    let use_project = |request| c.experiment(&author.token, &p.id, request);
    let view = json!({"op":"providers_view"});
    assert!(manage(view.clone()).is_err());
    manage(json!({"op":"enable","enabled":true})).unwrap();
    assert!(use_project(view.clone()).is_err());
    let id = c.auth.require(&author.token, Role::Operator).unwrap().id;
    manage(json!({"op":"grant","principal":id,"role":"contributor"})).unwrap();
    let policy = json!({"op":"providers","allowed":[]});
    manage(policy.clone()).unwrap();
    let before = use_project(view.clone()).unwrap();
    assert!(use_project(policy).unwrap_err().contains("Forbidden"));
    let change = json!({"op":"credential","provider":"missing","scope":"project","value":"private-sentinel"});
    assert!(use_project(change).unwrap_err().contains("Forbidden"));
    assert_eq!(use_project(view.clone()).unwrap(), before);
    manage(json!({"op":"grant","principal":id,"role":"revoke"})).unwrap();
    assert!(use_project(view).is_err());
}
