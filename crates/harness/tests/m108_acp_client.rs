//! Outbound ACP client: registration records plus a one-turn driver exercised
//! against a scripted ACP agent (this test binary re-executed in agent mode).

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    Content, ContentBlock, ContentChunk, Implementation, InitializeResponse, NewSessionResponse,
    PermissionOption, PermissionOptionKind, Plan, PlanEntry, PlanEntryPriority, PlanEntryStatus,
    PromptResponse, RequestPermissionRequest, SessionNotification, SessionUpdate, StopReason,
    TextContent, ToolCall, ToolCallContent, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
    ToolKind,
};
use harness::acp_client::{
    AcpAgentRecord, AcpAgentRegistry, AcpTimeouts, GitReconciliation, TurnOutcome,
};
use harness::chat_model::ChatEvent;
use harness::controller::Controller;
use harness::sandbox::Mode;
use harness::tool_permissions::{PermissionSet, ToolPermission, ToolRule};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Set in the child process to make this test binary act as the scripted ACP
/// agent instead of the driver. Also declared in the record's `env_names` so
/// the value reaches the agent through the sandbox env allowlist.
const AGENT_MODE: &str = "ACP_SCRIPTED_AGENT";
/// A secret declared by the record; the agent must receive its value and the
/// test must prove undeclared controller env (ENTROPY_TOKEN/ENTROPY_URL) does
/// not leak into the agent.
const TEST_SECRET: &str = "ACP_TEST_SECRET";
const SECRET_VALUE: &str = "s3cret-delivered";
const DRIVER_TEST: &str = "outbound_acp_client_drives_one_prompt_turn";

#[test]
fn registrations_cannot_forward_controller_authority() {
    let record = AcpAgentRecord {
        name: "external".into(),
        command: "/bin/false".into(),
        args: vec![],
        env_names: vec!["ENTROPY_TOKEN".into()],
    };
    assert!(record.validate().is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn operator_runs_and_loads_only_registered_acp_sessions() {
    let state = Controller::scratch("acp-api");
    let root = Controller::scratch("acp-enrolled");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(
        &root,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@local",
            "commit",
            "--allow-empty",
            "-qm",
            "initial",
        ],
    );
    let ctl = Arc::new(Controller::open_fixture(&state, 1).unwrap());
    let project = ctl.board.create_project("outbound").unwrap().id;
    harness::git_projects::locate(&ctl.board, &project, root.to_str().unwrap()).unwrap();
    let admin = ctl
        .auth
        .setup_owner("owner", "test-password")
        .unwrap()
        .unwrap();
    ctl.auth
        .set_password("operator", harness::auth::Role::Operator, "test-password")
        .unwrap();
    let operator = ctl
        .auth
        .authenticate("operator", "test-password")
        .unwrap()
        .unwrap();
    let api = harness::server::Api::new(ctl.clone());
    let call = |method: &str, path: &str, body: &Value, token: &str| {
        api.handle_with_auth(method, path, &body.to_string(), Some(token))
    };
    let register = "/api/acp/agents/fixture";
    let record = json!({"name":"fixture","command":"/usr/bin/python3","args":["-I","-c",r#"
import json,sys,pathlib
def reply(i,x): print(json.dumps(dict(jsonrpc='2.0',id=i,result=x)),flush=True)
for line in sys.stdin:
 m=json.loads(line); p=m.get('params',{}); method=m['method']; i=m.get('id')
 if method=='initialize': reply(i,{'protocolVersion':1,'agentCapabilities':{'loadSession':True}})
 elif method=='session/new': (pathlib.Path.home()/'history').write_text('remote-1'); reply(i,{'sessionId':'remote-1'})
 elif method=='session/load':
  assert p['sessionId']==(pathlib.Path.home()/'history').read_text(); pathlib.Path('loaded').touch(); reply(i,{})
 elif method=='session/prompt':
  text=p['prompt'][0]['text']; pathlib.Path('received').write_text(text)
  if text!='hang': reply(i,{'stopReason':'end_turn'})
 elif method=='session/cancel': pathlib.Path('cancelled').touch()
"#]});
    assert_eq!(call("PUT", register, &record, &operator.token).0, 403);
    assert_eq!(call("PUT", register, &record, &admin.token).0, 200);
    let prompt = format!("/api/projects/{project}/acp/prompt");
    assert_eq!(
        call(
            "POST",
            &prompt,
            &json!({"agent":"fixture","prompt":"hi","checkout":"/"}),
            &operator.token
        )
        .0,
        400
    );
    let (status, body) = call(
        "POST",
        &prompt,
        &json!({"agent":"fixture","prompt":"first"}),
        &operator.token,
    );
    assert_eq!(status, 202, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let wait = |condition: &dyn Fn() -> bool| {
        let start = Instant::now();
        while !condition() {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "{:?}",
                ctl.sessions.transcript(&id)
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    wait(&|| {
        ctl.sessions.get(&id).unwrap().unwrap().status
            == harness::sessions::SessionStatus::Completed
    });
    assert_eq!(
        std::fs::read_to_string(root.join("received")).unwrap(),
        "first"
    );
    let (_, body) = call(
        "POST",
        &prompt,
        &json!({"agent":"fixture","session_id":id,"prompt":"hang"}),
        &operator.token,
    );
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["session_id"],
        id,
        "{body}"
    );
    wait(&|| {
        std::fs::read_to_string(root.join("received"))
            .ok()
            .as_deref()
            == Some("hang")
    });
    assert!(root.join("loaded").exists());
    let (status, resources) = call("GET", "/api/resources", &Value::Null, &operator.token);
    assert_eq!(status, 200);
    let resources: Value = serde_json::from_str(&resources).unwrap();
    assert!(resources["resources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["name"] == "build"
            && r["holders"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["session_id"] == id)));
    assert_eq!(
        call(
            "POST",
            &prompt,
            &json!({"agent":"fixture","session_id":id,"prompt":"duplicate"}),
            &operator.token
        )
        .0,
        400
    );
    assert_eq!(
        call(
            "POST",
            &format!("/api/sessions/{id}/stop"),
            &json!({"project_id":project}),
            &operator.token
        )
        .0,
        200
    );
    wait(&|| root.join("cancelled").exists());
    wait(&|| {
        ctl.sessions
            .transcript(&id)
            .unwrap()
            .iter()
            .filter(|e| e.role == "acp_git")
            .count()
            == 2
    });
    assert_eq!(
        call("DELETE", register, &Value::Null, &operator.token).0,
        403
    );
    assert_eq!(call("DELETE", register, &Value::Null, &admin.token).0, 200);
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::remove_dir_all(&state).unwrap();
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

struct Fixture {
    dir: PathBuf,
    controller: Arc<Controller>,
    project: String,
    checkout: PathBuf,
    record: AcpAgentRecord,
    registry: AcpAgentRegistry,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let dir = Controller::scratch(&format!("m108-{tag}"));
        let controller = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
        let project = controller.board.create_project("m108").unwrap().id;
        // Deterministic sandbox: the unconfined branch of Sandbox::spawn keeps
        // the same env-clear + allowlist behaviour without depending on host
        // bubblewrap availability inside the test run.
        let mut settings = controller.board.project_settings(&project).unwrap();
        settings.sandbox.mode = Mode::Off;
        controller
            .board
            .set_project_settings(&project, &settings)
            .unwrap();
        let checkout = dir.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        git(&checkout, &["init", "-q"]);
        git(&checkout, &["config", "user.email", "m108@entropy.local"]);
        git(&checkout, &["config", "user.name", "m108"]);
        std::fs::write(checkout.join("seed.txt"), "seed\n").unwrap();
        git(&checkout, &["add", "seed.txt"]);
        git(&checkout, &["commit", "-qm", "seed"]);
        let record = AcpAgentRecord {
            name: format!("m108-scripted-{tag}"),
            command: std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            args: vec![
                "--exact".to_string(),
                DRIVER_TEST.to_string(),
                // --quiet keeps libtest's status lines off the agent's
                // protocol channel; the remainder is tolerated as malformed.
                "--quiet".to_string(),
                "--test-threads=1".to_string(),
            ],
            env_names: vec![AGENT_MODE.to_string(), TEST_SECRET.to_string()],
        };
        let registry = AcpAgentRegistry::open(&dir.join("acp-agents.sqlite")).unwrap();
        registry.put(&record).unwrap();
        Self {
            dir,
            controller,
            project,
            checkout,
            record,
            registry,
        }
    }

    /// Round-trip the record through the registry so the driver consumes the
    /// stored form, not a hand-built one.
    fn stored_record(&self) -> AcpAgentRecord {
        self.registry.get(&self.record.name).unwrap().unwrap()
    }
}

struct Run {
    outcome: Result<TurnOutcome, String>,
    events: Vec<Value>,
}

fn describe(event: ChatEvent) -> Value {
    match event {
        ChatEvent::Thinking(text) => json!({"event": "thinking", "text": text}),
        ChatEvent::Delta(text) => json!({"event": "delta", "text": text}),
        ChatEvent::ToolCall {
            id,
            name,
            arguments,
        } => json!({"event": "tool_call", "id": id, "name": name, "arguments": arguments}),
        ChatEvent::ToolProgress(text) => json!({"event": "tool_progress", "text": text}),
        ChatEvent::ToolResult {
            id, name, output, ..
        } => json!({"event": "tool_result", "id": id, "name": name, "output": output}),
        ChatEvent::Plan(value) => json!({"event": "plan", "value": value}),
        ChatEvent::AwaitingApproval {
            id,
            name,
            request_id,
            arguments,
            remember_options,
            ..
        } => json!({
            "event": "awaiting_approval", "id": id, "name": name,
            "request_id": request_id, "arguments": arguments,
            "remember_options": remember_options,
        }),
        ChatEvent::ApprovalResolved {
            request_id,
            state,
            remembered,
            ..
        } => json!({
            "event": "approval_resolved", "request_id": request_id,
            "state": state, "remembered": remembered,
        }),
        other => {
            let _ = other;
            json!({"event": "other"})
        }
    }
}

fn run_turn(
    fx: &Fixture,
    scenario: &str,
    timeouts: &AcpTimeouts,
    approver: Option<Arc<Controller>>,
) -> Run {
    // The record references the scenario by name; the driver reads the value
    // from the controller environment at spawn time, exactly like a secret.
    let _lock = scenario_lock();
    std::env::set_var(AGENT_MODE, scenario);
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink_events = events.clone();
    let mut sink = |event: ChatEvent| {
        let described = describe(event);
        if described["event"] == "awaiting_approval" {
            if let Some(controller) = &approver {
                let controller = controller.clone();
                let request_id = described["request_id"].as_str().unwrap().to_owned();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(300));
                    controller.permissions.approve(&request_id).unwrap();
                });
            }
        }
        sink_events.lock().unwrap().push(described);
    };
    let outcome = harness::acp_client::run_prompt_turn(
        &fx.controller.board,
        &fx.controller.sessions,
        &fx.controller.permissions,
        &fx.stored_record(),
        &fx.project,
        &fx.checkout,
        "List the files and create agent-made.txt",
        timeouts,
        Some(&mut sink),
    );
    let collected = events.lock().unwrap().clone();
    drop(events);
    Run {
        outcome,
        events: collected,
    }
}

fn events_named<'a>(events: &'a [Value], name: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| event["event"] == name)
        .collect()
}

fn wait_for_file(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    path.exists()
}

fn transcript_texts(controller: &Controller, session_id: &str) -> Vec<(String, String)> {
    controller
        .sessions
        .transcript(session_id)
        .unwrap()
        .into_iter()
        .map(|entry| (entry.role, entry.text))
        .collect()
}

#[test]
fn outbound_acp_client_drives_one_prompt_turn() {
    if let Some(scenario) = std::env::var(AGENT_MODE).ok() {
        scripted_agent(&scenario);
        return;
    }
    std::env::set_var(TEST_SECRET, SECRET_VALUE);
    std::env::set_var("ENTROPY_TOKEN", "leak-check");
    std::env::set_var("ENTROPY_URL", "http://leak.invalid");

    // --- S1: saved Allow policy auto-allows once; full capture + Git reconciliation.
    {
        let fx = Fixture::new("allow");
        let mut rules = PermissionSet::new(ToolPermission::Ask);
        rules
            .rules
            .push(ToolRule::legacy("m108_tool", ToolPermission::Allow));
        fx.controller
            .permissions
            .set(&fx.record.name, &rules)
            .unwrap();

        let timeouts = AcpTimeouts {
            approval: Duration::from_secs(5),
            ..Default::default()
        };
        let run = run_turn(&fx, "capture", &timeouts, None);
        let outcome = run.outcome.expect("turn must succeed");
        assert_eq!(outcome.stop_reason, "end_turn");
        assert_eq!(
            outcome.agent_info.as_ref().unwrap()["name"],
            "scripted-acp-agent"
        );

        // Captured session updates reach the sink as ChatEvents. A saved
        // Allow policy must not open the operator inbox.
        assert!(
            !run.events
                .iter()
                .any(|event| event["event"] == "awaiting_approval"),
            "a saved Allow policy must not open the operator inbox: {:?}",
            run.events
        );
        assert!(run
            .events
            .iter()
            .any(|event| event["event"] == "delta"
                && event["text"] == "Hello from the scripted agent"));
        assert!(run.events.iter().any(|event| event["event"] == "thinking"));
        assert!(run.events.iter().any(|event| event["event"] == "plan"));
        let tool_calls = events_named(&run.events, "tool_call");
        assert_eq!(tool_calls.len(), 1);
        assert_eq!(tool_calls[0]["name"], "m108_tool");
        assert!(run
            .events
            .iter()
            .any(|event| event["event"] == "tool_progress"));
        assert!(run
            .events
            .iter()
            .any(|event| event["event"] == "tool_result"));

        // initialize pinned protocolVersion 1 and session/new used the checkout.
        let initialized = std::fs::read_to_string(fx.checkout.join("agent-initialized")).unwrap();
        assert_eq!(initialized.trim(), "1");
        let cwd = std::fs::read_to_string(fx.checkout.join("agent-session-new")).unwrap();
        assert_eq!(
            Path::new(cwd.trim()).canonicalize().unwrap(),
            fx.checkout.canonicalize().unwrap()
        );

        // The declared secret arrives; undeclared controller authority does not.
        let env_report: Value = serde_json::from_str(
            &std::fs::read_to_string(fx.checkout.join("agent-env-report.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(env_report["secret"], SECRET_VALUE);
        assert!(env_report["token"].is_null());
        assert!(env_report["url"].is_null());
        assert_eq!(env_report["path"], true);

        // The allow-always option was offered but never selected.
        let permission: Value = serde_json::from_str(
            &std::fs::read_to_string(fx.checkout.join("agent-permission.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(permission["outcome"], "selected");
        assert_eq!(permission["option_id"], "opt-once");

        // Git reconciliation attributes the agent's file edit to the turn and
        // records it without committing.
        let recon: GitReconciliation = outcome.git;
        assert!(recon.repository);
        assert_eq!(recon.head_before, recon.head_after);
        assert!(
            recon
                .changed_files
                .iter()
                .any(|file| file.contains("agent-made.txt")),
            "changed files: {:?}",
            recon.changed_files
        );
        assert!(
            recon
                .changed_files
                .iter()
                .any(|file| file.contains("seed.txt")),
            "changed files: {:?}",
            recon.changed_files
        );
        assert!(recon.diff.contains("touched by the scripted agent"));
        assert!(fx.checkout.join("agent-made.txt").exists());
        let status = git(&fx.checkout, &["status", "--porcelain"]);
        assert!(
            status.contains("agent-made.txt"),
            "the turn must not commit: {status}"
        );

        // Transcript: user prompt, assistant text, tool result, git attribution.
        let transcript = transcript_texts(&fx.controller, &outcome.session_id);
        assert!(transcript
            .iter()
            .any(|(role, text)| role == "user" && text.contains("create agent-made.txt")));
        assert!(transcript
            .iter()
            .any(|(role, text)| role == "assistant"
                && text.contains("Hello from the scripted agent")));
        assert!(transcript.iter().any(|(role, text)| role == "tool"
            && text.contains("m108_tool")
            && text.contains("wrote agent-made.txt")));
        assert!(transcript
            .iter()
            .any(|(role, text)| role == "acp_git" && text.contains("agent-made.txt")));

        // Teardown: the agent saw stdin EOF and exited on its own.
        assert!(wait_for_file(
            &fx.checkout.join("agent-exited"),
            Duration::from_secs(5)
        ));
        std::fs::remove_dir_all(&fx.dir).unwrap();
    }

    // --- S2: no saved policy defaults to Ask; the operator approves via the inbox.
    {
        let fx = Fixture::new("ask-approve");
        let timeouts = AcpTimeouts {
            approval: Duration::from_secs(10),
            ..Default::default()
        };
        let run = run_turn(&fx, "capture", &timeouts, Some(fx.controller.clone()));
        let outcome = run.outcome.expect("approved turn must succeed");
        assert_eq!(outcome.stop_reason, "end_turn");
        let awaiting = events_named(&run.events, "awaiting_approval");
        assert_eq!(awaiting.len(), 1);
        // Exact-request binding: the event names the request and offers only
        // the once option (never a silent allow-always).
        assert_eq!(awaiting[0]["name"], "m108_tool");
        assert_eq!(awaiting[0]["remember_options"], json!(["once"]));
        assert!(!awaiting[0]["request_id"].as_str().unwrap().is_empty());
        let resolved = events_named(&run.events, "approval_resolved");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0]["state"], "approved");
        let permission: Value = serde_json::from_str(
            &std::fs::read_to_string(fx.checkout.join("agent-permission.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(permission["option_id"], "opt-once");
        std::fs::remove_dir_all(&fx.dir).unwrap();
    }

    // --- S3: Ask with nobody at the inbox fails closed after the approval timeout.
    {
        let fx = Fixture::new("ask-timeout");
        let timeouts = AcpTimeouts {
            approval: Duration::from_secs(1),
            ..Default::default()
        };
        let run = run_turn(&fx, "capture", &timeouts, None);
        let outcome = run.outcome.expect("denied tool still ends the turn");
        assert_eq!(outcome.stop_reason, "end_turn");
        let resolved = events_named(&run.events, "approval_resolved");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0]["state"], "expired");
        let permission: Value = serde_json::from_str(
            &std::fs::read_to_string(fx.checkout.join("agent-permission.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(permission["outcome"], "selected");
        assert_eq!(permission["option_id"], "opt-reject");
        std::fs::remove_dir_all(&fx.dir).unwrap();
    }

    // --- S4: a saved Deny rule rejects without opening the inbox.
    {
        let fx = Fixture::new("deny-policy");
        let mut rules = PermissionSet::new(ToolPermission::Ask);
        rules
            .rules
            .push(ToolRule::legacy("m108_tool", ToolPermission::Deny));
        fx.controller
            .permissions
            .set(&fx.record.name, &rules)
            .unwrap();
        let timeouts = AcpTimeouts {
            approval: Duration::from_secs(5),
            ..Default::default()
        };
        let run = run_turn(&fx, "capture", &timeouts, None);
        let outcome = run.outcome.expect("turn must succeed");
        assert_eq!(outcome.stop_reason, "end_turn");
        assert!(
            !run.events
                .iter()
                .any(|event| event["event"] == "awaiting_approval"),
            "a saved Deny must not open the operator inbox"
        );
        let permission: Value = serde_json::from_str(
            &std::fs::read_to_string(fx.checkout.join("agent-permission.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(permission["outcome"], "selected");
        assert_eq!(permission["option_id"], "opt-reject");
        std::fs::remove_dir_all(&fx.dir).unwrap();
    }

    // --- S5: a hung turn is cancelled on the prompt timeout; the agent sees
    // session/cancel and exits on stdin EOF.
    {
        let fx = Fixture::new("cancel");
        let timeouts = AcpTimeouts {
            prompt: Duration::from_secs(2),
            ..Default::default()
        };
        let run = run_turn(&fx, "hang", &timeouts, None);
        assert!(
            run.outcome.is_err(),
            "a timed-out turn must fail: {:?}",
            run.outcome
        );
        assert!(wait_for_file(
            &fx.checkout.join("agent-cancel-received"),
            Duration::from_secs(5)
        ));
        assert!(wait_for_file(
            &fx.checkout.join("agent-exited"),
            Duration::from_secs(5)
        ));
        std::fs::remove_dir_all(&fx.dir).unwrap();
    }
}

#[test]
fn outbound_acp_agent_registry_records() {
    let dir = Controller::scratch("m108-registry");
    std::fs::create_dir_all(&dir).unwrap();
    let registry = AcpAgentRegistry::open(&dir.join("acp-agents.sqlite")).unwrap();
    let record = AcpAgentRecord {
        name: "antigravity".into(),
        command: "/usr/bin/antigravity-acp".into(),
        args: vec!["--stdio".into()],
        env_names: vec!["ANTIGRAVITY_TOKEN".into()],
    };
    registry.put(&record).unwrap();
    // put is an upsert keyed by name.
    let mut updated = record.clone();
    updated.args = vec!["--stdio".into(), "--verbose".into()];
    registry.put(&updated).unwrap();
    assert_eq!(registry.list().unwrap(), vec![updated.clone()]);
    assert_eq!(registry.get("antigravity").unwrap(), Some(updated));
    assert!(registry.get("missing").unwrap().is_none());
    assert!(registry.remove("antigravity").unwrap());
    assert!(!registry.remove("antigravity").unwrap());

    let mut bad = record.clone();
    bad.name = " ".into();
    assert!(bad.validate().is_err());
    let mut bad = record;
    bad.command = String::new();
    assert!(bad.validate().is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

// ---------------------------------------------------------------------------
// Scripted ACP agent: JSON-RPC over stdin/stdout. Wire messages are built
// with the same schema types the driver consumes, so the fixture cannot drift
// from the protocol.
// ---------------------------------------------------------------------------

fn scripted_agent(scenario: &str) {
    let cwd = std::env::current_dir().unwrap();
    let env_report = json!({
        "secret": std::env::var(TEST_SECRET).ok(),
        "token": std::env::var("ENTROPY_TOKEN").ok(),
        "url": std::env::var("ENTROPY_URL").ok(),
        "path": std::env::var("PATH").is_ok(),
    });
    std::fs::write(cwd.join("agent-env-report.json"), env_report.to_string()).unwrap();

    let mut input = BufReader::new(std::io::stdin());
    let mut prompt_id: Option<Value> = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).unwrap_or(0) == 0 {
            // stdin EOF: the client finished its shutdown ladder.
            std::fs::write(cwd.join("agent-exited"), "eof\n").unwrap();
            return;
        }
        let message: Value = match serde_json::from_str(line.trim()) {
            Ok(value) => value,
            Err(_) => continue,
        };
        let method = message["method"].as_str().unwrap_or_default();
        let id = message.get("id").cloned();
        match method {
            "initialize" => {
                if scenario == "delayed-init" {
                    std::thread::sleep(Duration::from_secs(3));
                }
                std::fs::write(
                    cwd.join("agent-initialized"),
                    format!("{}\n", message["params"]["protocolVersion"]),
                )
                .unwrap();
                respond_typed(
                    id,
                    &InitializeResponse::new(ProtocolVersion::V1)
                        .agent_info(Implementation::new("scripted-acp-agent", "0.1.0")),
                );
            }
            "session/new" => {
                std::fs::write(
                    cwd.join("agent-session-new"),
                    format!("{}\n", message["params"]["cwd"].as_str().unwrap_or("")),
                )
                .unwrap();
                match scenario {
                    "catalog"
                    | "model-select"
                    | "model-select-rejected"
                    | "model-select-unconfirmed" => {
                        respond_typed(
                            id,
                            &NewSessionResponse::new("ses-scripted-1").config_options(Some(vec![
                                model_catalog_option("m-current".to_string()),
                            ])),
                        );
                    }
                    "catalog-legacy" | "legacy-select" | "legacy-select-rejected" => respond_raw(
                        id,
                        json!({"sessionId": "ses-scripted-1", "models": {
                            "currentModelId": "legacy-1",
                            "availableModels": [
                                {"modelId": "legacy-1", "name": "Legacy One", "description": "old"},
                                {"modelId": "legacy-2", "name": "Legacy Two"},
                            ],
                        }}),
                    ),
                    _ => respond_typed(id, &NewSessionResponse::new("ses-scripted-1")),
                }
            }
            "session/set_model" => {
                let model_id = message["params"]["modelId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                write_json(
                    &cwd.join("agent-set-model.json"),
                    &json!({"model_id": model_id}),
                );
                if scenario == "legacy-select-rejected" {
                    respond_error(id.unwrap(), -32601, "unknown model");
                } else {
                    respond_raw(
                        id,
                        json!({"models": {"currentModelId": model_id, "availableModels": [
                            {"modelId": "legacy-1", "name": "Legacy One"},
                            {"modelId": "legacy-2", "name": "Legacy Two"},
                        ]}}),
                    );
                }
            }
            "session/set_config_option" => {
                // The request flattens the value: params.value is the value
                // id itself for a select option.
                let value = message["params"]["value"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let config_id = message["params"]["configId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                write_json(
                    &cwd.join("agent-set-model.json"),
                    &json!({"config_id": config_id, "value": value}),
                );
                if scenario == "model-select-rejected" {
                    respond_error(id.unwrap(), -32602, "model not offered");
                } else {
                    let current = if scenario == "model-select-unconfirmed" {
                        "m-current".to_string()
                    } else {
                        value.clone()
                    };
                    respond_typed(
                        id,
                        &SetSessionConfigOptionResponse::new(vec![model_catalog_option(current)]),
                    );
                }
            }
            "session/prompt" => {
                std::fs::write(
                    cwd.join("agent-prompt"),
                    message["params"]["prompt"].to_string(),
                )
                .unwrap();
                if scenario.starts_with("model-select")
                    || scenario.starts_with("legacy-select")
                    || scenario == "delayed-init"
                {
                    // Selection and startup scenarios answer the prompt
                    // directly; the capture and permission machinery is not
                    // part of them.
                    respond_typed(id, &PromptResponse::new(StopReason::EndTurn));
                    continue;
                }
                if scenario == "hang" {
                    prompt_id = id;
                    continue;
                }
                if scenario == "leak" {
                    leak_turn(&mut input);
                    respond_typed(id, &PromptResponse::new(StopReason::EndTurn));
                    continue;
                }
                capture_turn(&cwd);
                let outcome = permission_roundtrip(&mut input);
                write_json(&cwd.join("agent-permission.json"), &outcome);
                respond_typed(id, &PromptResponse::new(StopReason::EndTurn));
            }
            "session/cancel" => {
                std::fs::write(cwd.join("agent-cancel-received"), "yes\n").unwrap();
                if let Some(id) = prompt_id.take() {
                    respond_typed(Some(id), &PromptResponse::new(StopReason::Cancelled));
                }
            }
            _ => {
                // Answer only real requests; parse-error replies for
                // libtest's banner lines carry a null id.
                let requestable = id
                    .as_ref()
                    .is_some_and(|id| id.is_number() || id.is_string());
                if let (Some(id), true) = (id, requestable) {
                    respond_error(id, -32601, "method not found");
                }
            }
        }
    }
}

/// Stream one thought, one message, one plan and one tool call lifecycle.
fn capture_turn(cwd: &Path) {
    notify_update(SessionUpdate::AgentThoughtChunk(ContentChunk::new(
        ContentBlock::Text(TextContent::new("Thinking about the request")),
    )));
    notify_update(SessionUpdate::AgentMessageChunk(ContentChunk::new(
        ContentBlock::Text(TextContent::new("Hello from the scripted agent")),
    )));
    notify_update(SessionUpdate::Plan(Plan::new(vec![PlanEntry::new(
        "Create the file",
        PlanEntryPriority::Medium,
        PlanEntryStatus::Pending,
    )])));
    notify_update(SessionUpdate::ToolCall(
        ToolCall::new("call-1", "Create agent-made.txt")
            .name("m108_tool")
            .kind(ToolKind::Edit)
            .status(ToolCallStatus::InProgress)
            .raw_input(json!({"path": "agent-made.txt"})),
    ));
    std::fs::write(
        cwd.join("agent-made.txt"),
        "created by the scripted agent\n",
    )
    .unwrap();
    // Also modify a tracked file so the reconciliation diff has content.
    let mut seed = std::fs::read_to_string(cwd.join("seed.txt")).unwrap();
    seed.push_str("touched by the scripted agent\n");
    std::fs::write(cwd.join("seed.txt"), seed).unwrap();
    // A mid-run update without a terminal status: the driver reports it as
    // tool progress.
    notify_update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
        "call-1",
        ToolCallUpdateFields::new().title("Writing agent-made.txt"),
    )));
    notify_update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
        "call-1",
        ToolCallUpdateFields::new()
            .status(ToolCallStatus::Completed)
            .content(Some(vec![ToolCallContent::Content(Content::new(
                ContentBlock::Text(TextContent::new("wrote agent-made.txt")),
            ))])),
    )));
}

/// Echo the declared secret in every kind of update, split across chunks.
fn leak_turn(input: &mut BufReader<std::io::Stdin>) {
    let value = std::env::var(TEST_SECRET).unwrap();
    let (head, tail) = value.split_at(6);
    let chunk = |text: String| ContentChunk::new(ContentBlock::Text(TextContent::new(text)));
    notify_update(SessionUpdate::AgentThoughtChunk(chunk(format!(
        "think {head}"
    ))));
    notify_update(SessionUpdate::AgentThoughtChunk(chunk(format!(
        "{tail} thought"
    ))));
    notify_update(SessionUpdate::AgentMessageChunk(chunk(format!(
        "key {head}"
    ))));
    notify_update(SessionUpdate::AgentMessageChunk(chunk(format!(
        "{tail} done s3c"
    ))));
    notify_update(SessionUpdate::Plan(Plan::new(vec![PlanEntry::new(
        format!("Use {value}"),
        PlanEntryPriority::Medium,
        PlanEntryStatus::Pending,
    )])));
    notify_update(SessionUpdate::ToolCall(
        ToolCall::new("call-1", format!("echo {value}"))
            .status(ToolCallStatus::InProgress)
            .raw_input(json!({"command": format!("echo {value}")})),
    ));
    notify_update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
        "call-1",
        ToolCallUpdateFields::new()
            .status(ToolCallStatus::Completed)
            .content(Some(vec![ToolCallContent::Content(Content::new(
                ContentBlock::Text(TextContent::new(format!("printed {value}"))),
            ))])),
    )));
    let request = RequestPermissionRequest::new(
        "ses-scripted-1",
        ToolCallUpdate::new(
            "call-2",
            ToolCallUpdateFields::new()
                .title(format!("send {value}"))
                .raw_input(json!({"body": value})),
        ),
        vec![PermissionOption::new(
            "opt-reject",
            "Reject",
            PermissionOptionKind::RejectOnce,
        )],
    );
    write_line(
        &json!({"jsonrpc": "2.0", "id": 901, "method": "session/request_permission",
            "params": serde_json::to_value(&request).unwrap()})
        .to_string(),
    );
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let message: Value = serde_json::from_str(line.trim()).unwrap_or_default();
        if message["id"] == 901 {
            return;
        }
    }
}

#[test]
fn declared_secrets_are_redacted_from_events_and_transcript() {
    std::env::set_var(TEST_SECRET, SECRET_VALUE);
    let fx = Fixture::new("leak");
    let timeouts = AcpTimeouts {
        approval: Duration::from_secs(1),
        ..Default::default()
    };
    let run = run_turn(&fx, "leak", &timeouts, None);
    let outcome = run.outcome.expect("turn must succeed");
    let joined = |name: &str| {
        events_named(&run.events, name)
            .iter()
            .map(|event| event["text"].as_str().unwrap())
            .collect::<String>()
    };
    assert_eq!(joined("delta"), "key [REDACTED] done s3c");
    assert_eq!(joined("thinking"), "think [REDACTED] thought");
    let events = serde_json::to_string(&run.events).unwrap();
    assert!(!events.contains(SECRET_VALUE), "{events}");
    let rows = transcript_texts(&fx.controller, &outcome.session_id);
    assert!(rows.iter().any(|(role, _)| role == "tool"), "{rows:?}");
    assert!(
        rows.iter().all(|(_, text)| !text.contains(SECRET_VALUE)),
        "{rows:?}"
    );
    std::fs::remove_dir_all(&fx.dir).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn declared_secrets_are_redacted_from_recorded_updates_and_the_diff() {
    std::env::set_var(TEST_SECRET, SECRET_VALUE);
    let fx = Fixture::new("leak-bound");
    let ctl = fx.controller.clone();
    let checkout = Controller::scratch("m108-leak-checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    git(&checkout, &["init", "-q"]);
    std::fs::write(checkout.join("notes.txt"), "seed\n").unwrap();
    git(&checkout, &["add", "notes.txt"]);
    git(
        &checkout,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@local",
            "commit",
            "-qm",
            "seed",
        ],
    );
    harness::git_projects::locate(&ctl.board, &fx.project, checkout.to_str().unwrap()).unwrap();
    let script = r#"
import json,os,sys
def send(x): print(json.dumps(x),flush=True)
def chunk(t): send({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"remote-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":t}}}})
for line in sys.stdin:
 try: m=json.loads(line)
 except ValueError: continue
 meth=m.get("method",""); i=m.get("id")
 if meth=="initialize": r={"protocolVersion":1,"agentCapabilities":{"loadSession":False}}
 elif meth=="session/new": r={"sessionId":"remote-1"}
 elif meth=="session/prompt":
  v=os.environ["ACP_TEST_SECRET"]
  chunk("key "+v[:6]); chunk(v[6:]+" done s3c")
  open("notes.txt","a").write(v+"\n")
  r={"stopReason":"end_turn"}
 else: continue
 send({"jsonrpc":"2.0","id":i,"result":r})
"#;
    let mut record = python_record("leak-fixture", script);
    record.env_names = vec![TEST_SECRET.into()];
    ctl.acp_agents.put(&record).unwrap();
    let token = authed_operator(&ctl);
    let api = harness::server::Api::new(ctl.clone());
    let (status, body) = api.handle_with_auth(
        "POST",
        &format!("/api/projects/{}/acp/prompt", fx.project),
        &json!({"agent": record.name, "prompt": "hi"}).to_string(),
        Some(&token),
    );
    assert_eq!(status, 202, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let start = Instant::now();
    while ctl.sessions.get(&id).unwrap().unwrap().status
        == harness::sessions::SessionStatus::Running
    {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(50));
    }
    let rows = transcript_texts(&ctl, &id);
    let streamed: String = rows
        .iter()
        .filter(|(role, _)| role == "acp_update")
        .filter_map(|(_, text)| {
            serde_json::from_str::<Value>(text).unwrap()["content"]["text"]
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(streamed, "key [REDACTED] done s3c", "{rows:?}");
    assert!(rows.iter().any(|(role, _)| role == "acp_git"), "{rows:?}");
    assert!(
        rows.iter().all(|(_, text)| !text.contains(SECRET_VALUE)),
        "{rows:?}"
    );
    std::fs::remove_dir_all(&fx.dir).unwrap();
    std::fs::remove_dir_all(&checkout).unwrap();
}

#[test]
fn a_start_that_cannot_read_resource_limits_leaves_no_running_session() {
    let fx = Fixture::new("limits");
    let ctl = fx.controller.clone();
    let checkout = Controller::scratch("m108-limits-checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    git(&checkout, &["init", "-q"]);
    harness::git_projects::locate(&ctl.board, &fx.project, checkout.to_str().unwrap()).unwrap();
    let record = python_record("limits-fixture", "pass");
    ctl.acp_agents.put(&record).unwrap();
    let token = authed_operator(&ctl);
    let api = harness::server::Api::new(ctl.clone());
    rusqlite::Connection::open(fx.dir.join("resources.db"))
        .unwrap()
        .execute(
            "INSERT INTO settings VALUES (1,'broken') ON CONFLICT(id) DO UPDATE SET data='broken'",
            [],
        )
        .unwrap();
    let (status, body) = api.handle_with_auth(
        "POST",
        &format!("/api/projects/{}/acp/prompt", fx.project),
        &json!({"agent": record.name, "prompt": "hi"}).to_string(),
        Some(&token),
    );
    assert_ne!(status, 202, "{body}");
    assert!(ctl
        .sessions
        .list(Some(&fx.project))
        .unwrap()
        .iter()
        .all(|session| session.status != harness::sessions::SessionStatus::Running));
    std::fs::remove_dir_all(&fx.dir).unwrap();
    std::fs::remove_dir_all(&checkout).unwrap();
}

/// Ask for permission and report the outcome the client selected.
fn permission_roundtrip(input: &mut BufReader<std::io::Stdin>) -> Value {
    let request_id = 900;
    let request = RequestPermissionRequest::new(
        "ses-scripted-1",
        ToolCallUpdate::new(
            "call-1",
            ToolCallUpdateFields::new()
                .title("Create agent-made.txt")
                .name("m108_tool")
                .kind(ToolKind::Edit)
                .raw_input(json!({"path": "agent-made.txt"})),
        ),
        vec![
            PermissionOption::new("opt-once", "Allow once", PermissionOptionKind::AllowOnce),
            PermissionOption::new(
                "opt-always",
                "Allow always",
                PermissionOptionKind::AllowAlways,
            ),
            PermissionOption::new("opt-reject", "Reject", PermissionOptionKind::RejectOnce),
        ],
    );
    write_line(
        &json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "session/request_permission",
            "params": serde_json::to_value(&request).unwrap(),
        })
        .to_string(),
    );
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).unwrap_or(0) == 0 {
            return json!({"outcome": "eof"});
        }
        let message: Value = match serde_json::from_str(line.trim()) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if message.get("id") == Some(&json!(request_id)) && message.get("result").is_some() {
            // The response nests the tagged outcome:
            // {"outcome": {"outcome": "selected", "optionId": "..."}}.
            let outcome = &message["result"]["outcome"];
            return json!({
                "outcome": outcome_tag(outcome),
                "option_id": outcome["optionId"],
            });
        }
    }
}

fn outcome_tag(outcome: &Value) -> Value {
    match outcome["outcome"].as_str() {
        Some("selected") => json!("selected"),
        Some("cancelled") => json!("cancelled"),
        _ => json!("unknown"),
    }
}

fn notify_update(update: SessionUpdate) {
    let notification = SessionNotification::new("ses-scripted-1", update);
    write_line(
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": serde_json::to_value(&notification).unwrap(),
        })
        .to_string(),
    );
}

fn respond_typed<T: serde::Serialize>(id: Option<Value>, result: &T) {
    let Some(id) = id else { return };
    write_line(
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": serde_json::to_value(result).unwrap(),
        })
        .to_string(),
    );
}

fn respond_raw(id: Option<Value>, result: Value) {
    let Some(id) = id else { return };
    write_line(&json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string());
}

fn respond_error(id: Value, code: i64, message: &str) {
    write_line(
        &json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            .to_string(),
    );
}

fn write_line(line: &str) {
    writeln!(std::io::stdout(), "{line}").unwrap();
    std::io::stdout().flush().unwrap();
}

fn write_json(path: &Path, value: &Value) {
    std::fs::write(path, value.to_string()).unwrap();
}

// ---------------------------------------------------------------------------
// Model discovery and validated selection.
// ---------------------------------------------------------------------------

use agent_client_protocol::v1::schema::{
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectGroup,
    SessionConfigSelectOption, SetSessionConfigOptionResponse,
};

/// The scripted agent's model catalog: one grouped v1 model selector.
fn model_catalog_option(current: String) -> SessionConfigOption {
    SessionConfigOption::select(
        "model",
        "Model",
        current,
        agent_client_protocol::v1::schema::SessionConfigSelectOptions::Grouped(vec![
            SessionConfigSelectGroup::new(
                "provider-a",
                "Provider A",
                vec![
                    SessionConfigSelectOption::new("m-fast", "Fast").description("cheap and quick"),
                    SessionConfigSelectOption::new("m-deep", "Deep"),
                ],
            ),
            SessionConfigSelectGroup::new(
                "provider-b",
                "Provider B",
                vec![SessionConfigSelectOption::new("m-local", "Local")],
            ),
        ]),
    )
    .category(SessionConfigOptionCategory::Model)
}

fn discover(fx: &Fixture, scenario: &str) -> Result<harness::acp_client::AcpModelCatalog, String> {
    let _lock = scenario_lock();
    std::env::set_var(AGENT_MODE, scenario);
    harness::acp_client::discover_model_catalog(
        &fx.controller.board,
        &fx.stored_record(),
        &fx.project,
        &fx.checkout,
        &AcpTimeouts::default(),
    )
}

/// AGENT_MODE is process-wide and read by the spawned agent at launch, so
/// every scenario-using test holds this lock for the whole turn.
fn scenario_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|err| err.into_inner())
}

fn run_model_turn(
    fx: &Fixture,
    scenario: &str,
    model: Option<&str>,
) -> Result<TurnOutcome, String> {
    let _lock = scenario_lock();
    std::env::set_var(AGENT_MODE, scenario);
    harness::acp_client::run_prompt_turn_with_model(
        &fx.controller.board,
        &fx.controller.sessions,
        &fx.controller.permissions,
        &fx.stored_record(),
        &fx.project,
        &fx.checkout,
        "hi",
        model,
        &AcpTimeouts::default(),
        None,
    )
}

#[test]
fn acp_prompt_legacy_model_selection_uses_set_model_and_fails_closed() {
    // A legacy agent advertises models.availableModels; the choice is set
    // with session/set_model and the acknowledgment must confirm it.
    {
        let fx = Fixture::new("legacy-select-ok");
        let outcome =
            run_model_turn(&fx, "legacy-select", Some("legacy-2")).expect("turn must succeed");
        assert_eq!(outcome.stop_reason, "end_turn");
        let set: Value = serde_json::from_str(
            &std::fs::read_to_string(fx.checkout.join("agent-set-model.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(set["model_id"], "legacy-2");
        assert!(fx.checkout.join("agent-prompt").exists());
        std::fs::remove_dir_all(&fx.dir).unwrap();
    }
    // A stale choice is refused before any request reaches the agent.
    {
        let fx = Fixture::new("legacy-select-stale");
        let outcome = run_model_turn(&fx, "legacy-select", Some("m-missing"));
        assert!(
            outcome.is_err(),
            "a stale choice must fail closed: {outcome:?}"
        );
        assert!(!fx.checkout.join("agent-set-model.json").exists());
        assert!(!fx.checkout.join("agent-prompt").exists());
        std::fs::remove_dir_all(&fx.dir).unwrap();
    }
    // A rejected set fails the turn.
    {
        let fx = Fixture::new("legacy-select-rejected");
        let outcome = run_model_turn(&fx, "legacy-select-rejected", Some("legacy-2"));
        assert!(
            outcome.is_err(),
            "a rejected choice must fail closed: {outcome:?}"
        );
        assert!(!fx.checkout.join("agent-prompt").exists());
        std::fs::remove_dir_all(&fx.dir).unwrap();
    }
}

/// A python agent whose script body is embedded in a record. The scripted
/// test binary is not visible inside the required sandbox, so the controller
/// level fixtures use python instead.
fn python_record(name: &str, script: &str) -> AcpAgentRecord {
    AcpAgentRecord {
        name: name.into(),
        command: "/usr/bin/python3".into(),
        args: vec!["-I".into(), "-c".into(), script.into()],
        env_names: vec![],
    }
}

fn authed_operator(ctl: &std::sync::Arc<harness::controller::Controller>) -> String {
    ctl.auth
        .setup_owner("owner", "test-password")
        .unwrap()
        .unwrap();
    ctl.auth
        .set_password("operator", harness::auth::Role::Operator, "test-password")
        .unwrap();
    ctl.auth
        .authenticate("operator", "test-password")
        .unwrap()
        .unwrap()
        .token
}

#[test]
fn acp_prompt_records_the_starting_marker_before_agent_init() {
    let fx = Fixture::new("starting");
    let ctl = fx.controller.clone();
    let checkout = Controller::scratch("m108-starting-checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    git(&checkout, &["init", "-q"]);
    harness::git_projects::locate(&ctl.board, &fx.project, checkout.to_str().unwrap()).unwrap();
    // The agent delays its initialize answer; the marker must already exist
    // while the handshake is still pending.
    let script = r#"
import json,sys,time
for line in sys.stdin:
 try: m=json.loads(line)
 except ValueError: continue
 meth=m.get("method",""); i=m.get("id")
 if meth=="initialize": time.sleep(3); r={"protocolVersion":1,"agentCapabilities":{"loadSession":False}}
 elif meth=="session/new": r={"sessionId":"remote-1"}
 elif meth=="session/prompt": r={"stopReason":"end_turn"}
 else: continue
 print(json.dumps({"jsonrpc":"2.0","id":i,"result":r}),flush=True)
"#;
    let record = python_record("starting-fixture", script);
    ctl.acp_agents.put(&record).unwrap();
    let token = authed_operator(&ctl);
    let api = harness::server::Api::new(ctl.clone());
    let (status, body) = api.handle_with_auth(
        "POST",
        &format!("/api/projects/{}/acp/prompt", fx.project),
        &json!({"agent": record.name, "prompt": "hi"}).to_string(),
        Some(&token),
    );
    assert_eq!(status, 202, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    // Fail-closed marker: present before the agent has initialized.
    let roles: Vec<String> = ctl
        .sessions
        .transcript(&id)
        .unwrap()
        .into_iter()
        .map(|entry| entry.role)
        .collect();
    assert!(
        roles.iter().any(|role| role == "acp_starting"),
        "the starting marker must exist before the agent initializes: {roles:?}"
    );
    let wait = |condition: &dyn Fn() -> bool| {
        let start = Instant::now();
        while !condition() {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    wait(&|| {
        ctl.sessions.get(&id).unwrap().unwrap().status
            == harness::sessions::SessionStatus::Completed
    });
    std::fs::remove_dir_all(&fx.dir).unwrap();
    std::fs::remove_dir_all(&checkout).unwrap();
}

#[test]
fn acp_models_resume_discovery_loads_the_bound_session() {
    let fx = Fixture::new("resume-discovery");
    let ctl = fx.controller.clone();
    let checkout = Controller::scratch("m108-resume-checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    git(&checkout, &["init", "-q"]);
    harness::git_projects::locate(&ctl.board, &fx.project, checkout.to_str().unwrap()).unwrap();
    let script = r#"
import json,sys
option={"id":"model","name":"Model","category":"model","type":"select","currentValue":"m-loaded","options":[{"value":"m-fast","name":"Fast"},{"value":"m-deep","name":"Deep"}]}
for line in sys.stdin:
 try: m=json.loads(line)
 except ValueError: continue
 meth=m.get("method",""); i=m.get("id"); p=m.get("params",{})
 if meth=="initialize": r={"protocolVersion":1,"agentCapabilities":{"loadSession":True}}
 elif meth=="session/new": r={"sessionId":"remote-r1"}
 elif meth=="session/load":
  assert p["sessionId"]=="remote-r1"
  r={"configOptions":[option]}
 elif meth=="session/prompt": r={"stopReason":"end_turn"}
 else: continue
 print(json.dumps({"jsonrpc":"2.0","id":i,"result":r}),flush=True)
"#;
    let record = python_record("resume-fixture", script);
    ctl.acp_agents.put(&record).unwrap();
    let token = authed_operator(&ctl);
    let api = harness::server::Api::new(ctl.clone());
    let (status, body) = api.handle_with_auth(
        "POST",
        &format!("/api/projects/{}/acp/prompt", fx.project),
        &json!({"agent": record.name, "prompt": "hi"}).to_string(),
        Some(&token),
    );
    assert_eq!(status, 202, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let wait = |condition: &dyn Fn() -> bool| {
        let start = Instant::now();
        while !condition() {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    wait(&|| {
        ctl.sessions.get(&id).unwrap().unwrap().status
            == harness::sessions::SessionStatus::Completed
    });
    // Discovery against the session must load it, not create a new one.
    let (status, body) = api.handle_with_auth(
        "POST",
        &format!("/api/projects/{}/acp/models", fx.project),
        &json!({"agent": record.name, "session_id": id}).to_string(),
        Some(&token),
    );
    assert_eq!(status, 200, "{body}");
    let catalog: Value = serde_json::from_str(&body).unwrap();
    // The catalog came from session/load of the bound session, so it carries
    // the loaded current, not anything a fresh session/new would report.
    assert_eq!(catalog["current_model_id"], "m-loaded");
    assert_eq!(catalog["models"][0]["id"], "m-fast");
    std::fs::remove_dir_all(&fx.dir).unwrap();
    std::fs::remove_dir_all(&checkout).unwrap();
}

#[test]
fn acp_model_discovery_lists_the_grouped_v1_catalog() {
    let fx = Fixture::new("models-catalog");
    let catalog = discover(&fx, "catalog").expect("discovery must succeed");
    // Grouped options are flattened in group order; the current selection is
    // reported exactly as the agent sent it.
    assert_eq!(
        catalog.models,
        vec![
            harness::acp_client::AcpModelInfo {
                id: "m-fast".into(),
                name: "Fast".into(),
                description: Some("cheap and quick".into()),
            },
            harness::acp_client::AcpModelInfo {
                id: "m-deep".into(),
                name: "Deep".into(),
                description: None,
            },
            harness::acp_client::AcpModelInfo {
                id: "m-local".into(),
                name: "Local".into(),
                description: None,
            },
        ]
    );
    assert_eq!(catalog.current_model_id.as_deref(), Some("m-current"));
    // Discovery persisted no chat transcript: no session exists at all.
    assert!(fx
        .controller
        .sessions
        .list(Some(&fx.project))
        .unwrap()
        .is_empty());
    std::fs::remove_dir_all(&fx.dir).unwrap();
}

#[test]
fn acp_model_discovery_falls_back_to_legacy_available_models() {
    let fx = Fixture::new("models-legacy");
    let catalog = discover(&fx, "catalog-legacy").expect("legacy discovery must succeed");
    assert_eq!(
        catalog.models,
        vec![
            harness::acp_client::AcpModelInfo {
                id: "legacy-1".into(),
                name: "Legacy One".into(),
                description: Some("old".into()),
            },
            harness::acp_client::AcpModelInfo {
                id: "legacy-2".into(),
                name: "Legacy Two".into(),
                description: None,
            },
        ]
    );
    assert_eq!(catalog.current_model_id.as_deref(), Some("legacy-1"));
    std::fs::remove_dir_all(&fx.dir).unwrap();
}

#[test]
fn acp_prompt_selects_the_model_and_fails_closed() {
    // A choice present in the catalog is set through the protocol before the
    // prompt, and the agent confirms it.
    {
        let fx = Fixture::new("model-ok");
        let outcome =
            run_model_turn(&fx, "model-select", Some("m-deep")).expect("turn must succeed");
        assert_eq!(outcome.stop_reason, "end_turn");
        let set: Value = serde_json::from_str(
            &std::fs::read_to_string(fx.checkout.join("agent-set-model.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(set["config_id"], "model");
        assert_eq!(set["value"], "m-deep");
        assert!(fx.checkout.join("agent-prompt").exists());
        std::fs::remove_dir_all(&fx.dir).unwrap();
    }
    // A stale choice is refused before any request reaches the agent.
    {
        let fx = Fixture::new("model-stale");
        let outcome = run_model_turn(&fx, "model-select", Some("m-missing"));
        assert!(
            outcome.is_err(),
            "a stale choice must fail closed: {outcome:?}"
        );
        assert!(!fx.checkout.join("agent-set-model.json").exists());
        assert!(!fx.checkout.join("agent-prompt").exists());
        std::fs::remove_dir_all(&fx.dir).unwrap();
    }
    // A rejected set fails the turn.
    {
        let fx = Fixture::new("model-rejected");
        let outcome = run_model_turn(&fx, "model-select-rejected", Some("m-deep"));
        assert!(
            outcome.is_err(),
            "a rejected choice must fail closed: {outcome:?}"
        );
        assert!(!fx.checkout.join("agent-prompt").exists());
        std::fs::remove_dir_all(&fx.dir).unwrap();
    }
    // An unconfirmed set fails the turn.
    {
        let fx = Fixture::new("model-unconfirmed");
        let outcome = run_model_turn(&fx, "model-select-unconfirmed", Some("m-deep"));
        assert!(
            outcome.is_err(),
            "an unconfirmed choice must fail closed: {outcome:?}"
        );
        assert!(!fx.checkout.join("agent-prompt").exists());
        std::fs::remove_dir_all(&fx.dir).unwrap();
    }
}

#[test]
fn acp_models_endpoint_requires_operator_and_reports_honestly() {
    let fx = Fixture::new("models-api");
    let ctl = fx.controller.clone();
    // The endpoint forces a required sandbox, so the checkout must not sit
    // inside the controller state directory. The agent is a python script:
    // the scripted test binary would not be visible inside the confinement.
    let checkout = Controller::scratch("m108-models-api-checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    git(&checkout, &["init", "-q"]);
    harness::git_projects::locate(&ctl.board, &fx.project, checkout.to_str().unwrap()).unwrap();
    let script = r#"
import json,sys
option={"id":"model","name":"Model","category":"model","type":"select","currentValue":"m-current","options":[{"group":"provider-a","name":"Provider A","options":[{"value":"m-fast","name":"Fast","description":"cheap and quick"},{"value":"m-deep","name":"Deep"}]},{"group":"provider-b","name":"Provider B","options":[{"value":"m-local","name":"Local"}]}]}
for line in sys.stdin:
 try: m=json.loads(line)
 except ValueError: continue
 meth=m.get("method",""); i=m.get("id")
 if meth=="initialize": r={"protocolVersion":1,"agentCapabilities":{"loadSession":False}}
 elif meth=="session/new": r={"sessionId":"remote-1","configOptions":[option]}
 else: continue
 print(json.dumps({"jsonrpc":"2.0","id":i,"result":r}),flush=True)
"#;
    let record = AcpAgentRecord {
        name: "models-api-fixture".into(),
        command: "/usr/bin/python3".into(),
        args: vec!["-I".into(), "-c".into(), script.into()],
        env_names: vec![],
    };
    ctl.acp_agents.put(&record).unwrap();
    ctl.auth
        .setup_owner("owner", "test-password")
        .unwrap()
        .unwrap();
    ctl.auth
        .set_password("operator", harness::auth::Role::Operator, "test-password")
        .unwrap();
    let operator = ctl
        .auth
        .authenticate("operator", "test-password")
        .unwrap()
        .unwrap();
    ctl.auth
        .set_password("viewer", harness::auth::Role::Viewer, "test-password")
        .unwrap();
    let viewer = ctl
        .auth
        .authenticate("viewer", "test-password")
        .unwrap()
        .unwrap();
    let api = harness::server::Api::new(ctl.clone());
    let call = |method: &str, path: &str, body: &Value, token: &str| {
        api.handle_with_auth(method, path, &body.to_string(), Some(token))
    };
    let path = format!("/api/projects/{}/acp/models", fx.project);
    let (status, body) = call(
        "POST",
        &path,
        &json!({"agent": record.name}),
        &operator.token,
    );
    assert_eq!(status, 200, "{body}");
    let catalog: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(catalog["models"][0]["id"], "m-fast");
    assert_eq!(catalog["models"][0]["name"], "Fast");
    assert_eq!(catalog["current_model_id"], "m-current");
    // The route is Operator-only and honest about unknown registrations.
    assert_eq!(
        call("POST", &path, &json!({"agent": record.name}), &viewer.token).0,
        403
    );
    assert_eq!(
        call("POST", &path, &json!({"agent": "nope"}), &operator.token).0,
        400
    );
    // Discovery never persisted a session.
    assert!(ctl.sessions.list(Some(&fx.project)).unwrap().is_empty());
    std::fs::remove_dir_all(&fx.dir).unwrap();
    std::fs::remove_dir_all(&checkout).unwrap();
}
