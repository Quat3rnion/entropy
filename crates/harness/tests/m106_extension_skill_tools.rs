//! Model-proposed lifecycle tools for skills, MCP server registrations and
//! plugins: the exact approval flow, proposer scopes, and the fail-closed
//! commit through the real recorded chat loop.

use harness::chat_model::ChatEvent;
use harness::controller::Controller;
use harness::extension_catalog::{ExtensionKind, ExtensionScope, ExtensionStatus};
use harness::extension_lifecycle::SkillChangeResult;
use harness::extension_source::RemoteSource;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, Remember};
use serde_json::{json, Value};
use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use tiny_http::{Header, Response, Server};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

const FIXTURE_TIMEOUT: Duration = Duration::from_secs(60);

/// Serve one scripted model reply, recording the request it answers.
fn respond(server: &Server, seen: &mpsc::Sender<Value>, reply: Value) {
    let mut request = server
        .recv_timeout(FIXTURE_TIMEOUT)
        .unwrap()
        .expect("model request");
    seen.send(serde_json::from_reader(request.as_reader()).unwrap())
        .unwrap();
    request
        .respond(
            Response::from_string(reply.to_string())
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap()),
        )
        .unwrap();
}

/// A mock model server. The responder thread waits indefinitely until the
/// test delivers its scripted replies (right before the first chat call), so
/// a slow, I/O-starved test setup cannot time the fixture out; each request
/// then still has a bounded wait.
fn mock() -> (String, mpsc::Receiver<Value>, mpsc::SyncSender<Vec<Value>>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    let (seen_tx, seen_rx) = mpsc::channel();
    let (replies_tx, replies_rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let replies = replies_rx.recv().unwrap();
        for reply in replies {
            respond(&server, &seen_tx, reply);
        }
    });
    (url, seen_rx, replies_tx)
}

fn fixture(url: &str, label: &str) -> (Controller, String, String) {
    let controller = Controller::open_fixture(&Controller::scratch(label), 1).unwrap();
    let project = controller.board.create_project("Main").unwrap().id;
    let session = controller
        .sessions
        .create("orchestrator", &project, "Skill proposals")
        .unwrap()
        .id;
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model",
            Some(url),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    (controller, project, session)
}

fn call(id: &str, tool: &str, args: &Value) -> Value {
    json!({
        "id":id, "type":"function",
        "function":{"name":tool,"arguments":args.to_string()}
    })
}

fn calls(invocations: Vec<Value>) -> Value {
    json!({"choices":[{"message":{"tool_calls":invocations}}]})
}

fn answer() -> Value {
    json!({"choices":[{"message":{"content":"Done"}}]})
}

fn skill_md(name: &str, description: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n{body}\n")
}

/// The tool results the model receives in one follow-up request.
fn tool_results(request: &Value) -> Vec<String> {
    request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["role"] == json!("tool"))
        .filter_map(|message| message["content"].as_str().map(str::to_string))
        .collect()
}

/// Approve one pending exact proposal as the signed-in owner and return the
/// stored preview for inspection.
fn approve(api: &Api, owner: &harness::auth::Session, request_id: &str) -> Value {
    let (status, pending) =
        api.handle_with_auth("GET", "/api/permissions/pending", "", Some(&owner.token));
    assert_eq!(status, 200, "{pending}");
    let pending: Vec<Value> = serde_json::from_str(&pending).unwrap();
    let row = pending
        .iter()
        .find(|row| row["id"] == request_id)
        .unwrap_or_else(|| panic!("pending approval {request_id} missing: {pending:?}"));
    let path = format!("/api/permissions/approvals/{request_id}/approve");
    // An unreviewed or mis-reviewed hash never approves an exact proposal.
    assert_eq!(
        api.handle_with_auth("POST", &path, "{}", Some(&owner.token))
            .0,
        400
    );
    let payload = json!({"reviewed_hash": row["arguments_hash"]}).to_string();
    let (status, body) = api.handle_with_auth("POST", &path, &payload, Some(&owner.token));
    assert_eq!(status, 200, "{body}");
    row["proposal"].clone()
}

fn staged_skills(controller: &Controller, project: &str) -> usize {
    controller
        .extensions
        .list(Some(&project), Some(ExtensionKind::Skill))
        .unwrap()
        .len()
}

#[cfg(target_os = "linux")]
fn grant_install(controller: &Controller, project: &str) {
    let policy = serde_json::from_value(json!({
        "default":"allow", "order":"last_match",
        "rules":[{"tool":"request_install","project":project,"permission":"allow"}]
    }))
    .unwrap();
    controller.permissions.set("orchestrator", &policy).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn sandbox_install_approval_publishes_the_reviewed_bundle_in_the_same_session() {
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "install-approved");
    grant_install(&controller, &project);
    let repo = harness::fixture::DisposableRepo::new("install-checkout");
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let dir = controller.dir.join("bundles").join(&project);
    let archive = dir.join("archives/catalog/fixture.tar");
    fs::create_dir_all(archive.parent().unwrap()).unwrap();
    fs::create_dir_all(dir.join("catalogs")).unwrap();
    fs::write(dir.join("fixture.txt"), "approved content").unwrap();
    assert!(Command::new("tar")
        .current_dir(&dir)
        .args(["-cf", "archives/catalog/fixture.tar", "fixture.txt"])
        .status()
        .unwrap()
        .success());
    let digest = harness::types::revision_of(&fs::read(&archive).unwrap());
    fs::write(dir.join("catalogs/catalog.json"),json!({"catalog":"catalog","entries":{"fixture":{"1.0":{"archive":"fixture.tar","sha256":digest}}}}).to_string()).unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let args =
        json!({"source":"catalog","name":"fixture","version":"1.0","reason":"Read the fixture"});
    replies
        .send(vec![
            calls(vec![call("install", "request_install", &args)]),
            calls(vec![call(
                "read-installed",
                "managed_shell",
                &json!({"command":"cat \"$HOME\"/.entropy-tool-catalog-fixture-1.0-*/fixture.txt"}),
            )]),
            answer(),
        ])
        .unwrap();
    let mut approvals = 0;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Install and read a tool",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval {
                    request_id,
                    name,
                    remember_options,
                    ..
                } = event
                {
                    assert_eq!(name, "request_install");
                    assert_eq!(remember_options, [Remember::Once]);
                    approvals += 1;
                    let approved = approve(&api, &owner, &request_id);
                    assert_eq!(approved["resolved"]["sha256"], digest);
                    assert_eq!(approved["project"], project);
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(approvals, 1);
    requests.recv().unwrap();
    let installed = tool_results(&requests.recv().unwrap());
    assert!(
        installed
            .last()
            .is_some_and(|r| r.contains("Installed fixture 1.0")),
        "{installed:?}"
    );
    let results = tool_results(&requests.recv().unwrap());
    assert!(
        results
            .last()
            .is_some_and(|r| r.contains("approved content")),
        "{results:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires ENTROPY_TEST_INPUTS, Chrome for Testing download and Linux bubblewrap"]
fn sandbox_install_browser_smoke() {
    let inputs = std::path::PathBuf::from(std::env::var_os("ENTROPY_TEST_INPUTS").unwrap());
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "install-browser");
    grant_install(&controller, &project);
    let repo = harness::fixture::DisposableRepo::new("browser-checkout");
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    fs::write(
        controller.dir.join("verification-inputs.json"),
        json!({(project.clone()):inputs}).to_string(),
    )
    .unwrap();
    assert!(Command::new("cp")
        .arg("-a")
        .arg(inputs.join("web/node_modules/playwright-core"))
        .arg(repo.path("playwright-core"))
        .status()
        .unwrap()
        .success());
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let args = json!({"source":"playwright","name":"chromium-headless-shell","version":"1208","reason":"Run browser checks"});
    let command = r#"set -eu
for root in "$HOME"/.entropy-tool-playwright-*; do
  PLAYWRIGHT_BROWSERS_PATH="$root" node -e '
    (async () => {
      const browser = await require("./playwright-core").chromium.launch();
      try {
        const page = await browser.newPage();
        await page.setContent("<title>workstation browser</title>");
        console.log(await page.title());
      } finally { await browser.close(); }
    })()'
done"#;
    replies
        .send(vec![
            calls(vec![call("browser", "request_install", &args)]),
            calls(vec![call(
                "launch",
                "managed_shell",
                &json!({"command":command}),
            )]),
            answer(),
        ])
        .unwrap();
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Install the browser and run the smoke check",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval {
                    request_id, name, ..
                } = event
                {
                    assert_eq!(name, "request_install");
                    let preview = approve(&api, &owner, &request_id);
                    assert_eq!(preview["resolved"]["browserVersion"], "145.0.7632.6");
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    requests.recv().unwrap();
    let installed = tool_results(&requests.recv().unwrap());
    assert!(
        installed
            .last()
            .unwrap()
            .contains("Installed chromium-headless-shell"),
        "{installed:?}"
    );
    let results = tool_results(&requests.recv().unwrap());
    let output = results.last().unwrap();
    assert!(
        output.starts_with("exit 0 ") && output.contains("workstation browser"),
        "{output}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn sandbox_install_denial_returns_to_the_same_model_without_downloading() {
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "install-denied");
    grant_install(&controller, &project);
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let args = json!({"source":"npm","name":"fixture-tool","version":"1.0.0","reason":"Check the fixture"});
    replies
        .send(vec![
            calls(vec![call("install", "request_install", &args)]),
            answer(),
        ])
        .unwrap();
    let mut approvals = 0;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Request a sandbox tool",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval {
                    request_id,
                    name,
                    remember_options,
                    ..
                } = event
                {
                    approvals += 1;
                    assert_eq!(name, "request_install");
                    assert_eq!(remember_options, [Remember::Once]);
                    let (status, body) = api.handle_with_auth(
                        "GET",
                        "/api/permissions/pending",
                        "",
                        Some(&owner.token),
                    );
                    assert_eq!(status, 200, "{body}");
                    let pending: Value = serde_json::from_str(&body).unwrap();
                    let preview = &pending[0]["proposal"];
                    assert_eq!(preview["project"], project);
                    for key in ["name", "source", "version", "reason"] {
                        assert_eq!(preview[key], args[key]);
                    }
                    let path = format!("/api/permissions/approvals/{request_id}/deny");
                    let (status, body) =
                        api.handle_with_auth("POST", &path, "", Some(&owner.token));
                    assert_eq!(status, 200, "{body}");
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(approvals, 1);
    let offered = requests.recv().unwrap();
    assert!(offered["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["function"]["name"] == "request_install"));
    let results = tool_results(&requests.recv().unwrap());
    assert!(
        results
            .last()
            .is_some_and(|r| r.to_lowercase().contains("denied")),
        "{results:?}"
    );
}

/// GREEN: an approved exact proposal stages an inert skill. The preview shows
/// the full text; the staged record keeps the reviewed bytes. A duplicate proposal is refused before any approval
/// exists, and a denied proposal stages nothing.
#[test]
fn an_approved_skill_create_stages_an_inert_skill_and_denials_stage_nothing() {
    let content = skill_md(
        "summaries",
        "Summarize the checks.",
        "Review the diff and report findings.",
    );
    let proposal = json!({"name":"summaries","scope":"project","content":content.clone()});
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "m106-skill-create");
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());

    replies
        .send(vec![
            calls(vec![call("create", "skill_create", &proposal)]),
            answer(),
            calls(vec![call("duplicate", "skill_create", &proposal)]),
            answer(),
        ])
        .unwrap();

    // First turn: the exact proposal is staged after a signed-in approval.
    let mut approvals = 0;
    let mut preview = Value::Null;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Propose a summaries skill",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval {
                    name,
                    request_id,
                    arguments,
                    remember_options,
                    ..
                } = event
                {
                    assert_eq!(name, "skill_create");
                    // The event shows the target only: proposed content never
                    // enters the transcript.
                    assert_eq!(arguments, json!({"name":"summaries","scope":"project"}));
                    assert_eq!(remember_options, [Remember::Once]);
                    approvals += 1;
                    preview = approve(&api, &owner, &request_id);
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(approvals, 1, "no exact approval requested");
    let first = requests.recv().unwrap();
    assert!(
        first["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "skill_create"),
        "model was not offered skill_create"
    );
    requests.recv().unwrap();

    // The approval binds the reviewed content digest and shows all of it.
    assert_eq!(preview["kind"], "skill_add");
    assert_eq!(preview["source"], json!({"kind":"created"}));
    assert_eq!(
        preview["content_digest"],
        json!(harness::types::revision_of(content.as_bytes()))
    );
    assert_eq!(preview["after"]["config"]["instructions"], json!(content));

    // The staged record is inert: Available, untrusted, no note, no install,
    // and not consumable. The reviewed bytes are stored unchanged.
    let records = controller
        .extensions
        .list(Some(&project), Some(ExtensionKind::Skill))
        .unwrap();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.status, ExtensionStatus::Available);
    assert!(!record.trusted);
    assert!(record.note.is_empty());
    assert!(record.installed_at.is_none());
    assert_eq!(record.config["instructions"], json!(content));
    assert!(controller.active_skills(&project).is_empty());

    // Second turn: the same proposal now meets an occupied target. It fails
    // at preparation, so no approval is ever requested and nothing is staged.
    approvals = 0;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Propose it again",
            None,
            None,
            &mut |event| {
                if matches!(event, ChatEvent::AwaitingApproval { .. }) {
                    approvals += 1;
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(approvals, 0, "an occupied target must not ask for approval");
    requests.recv().unwrap();
    let followup = requests.recv().unwrap();
    let results = tool_results(&followup);
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("already exists")),
        "{followup}"
    );
    assert_eq!(staged_skills(&controller, &project), 1);
}

/// RED: a denied exact proposal stages nothing, and the model is told.
#[test]
fn a_denied_skill_proposal_stages_nothing() {
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "m106-skill-denied");
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    replies
        .send(vec![
            calls(vec![call(
                "denied",
                "skill_create",
                &json!({
                    "name":"standards","scope":"project",
                    "content":skill_md("standards","Record exit status.","Record exit status.")
                }),
            )]),
            answer(),
        ])
        .unwrap();
    let mut asked = false;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Propose a standards skill",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                    asked = true;
                    let path = format!("/api/permissions/approvals/{request_id}/deny");
                    let (status, body) =
                        api.handle_with_auth("POST", &path, "", Some(&owner.token));
                    assert_eq!(status, 200, "{body}");
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert!(asked, "no exact approval requested");
    requests.recv().unwrap();
    let followup = requests.recv().unwrap();
    let results = tool_results(&followup);
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("denied")),
        "{followup}"
    );
    assert_eq!(staged_skills(&controller, &project), 0);
    assert!(controller.active_skills(&project).is_empty());
}

/// GREEN: a reviewed hub source is staged by its content digest. When the
/// source moves under its own entry id after the approval, the commit fails
/// closed and the model is told to request a new proposal. A fresh proposal
/// against the current bytes stages normally.
#[test]
fn a_refreshed_hub_source_invalidates_the_approved_add() {
    let original = skill_md(
        "summaries",
        "Review the diff.",
        "Review the diff carefully.",
    );
    let dir = harness::types::scratch_root().join(format!("m106-hub-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("reviewed")).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    std::fs::write(dir.join("reviewed").join("SKILL.md"), &original).unwrap();

    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "m106-skill-hub");
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let (status, body) = api.handle_with_auth(
        "POST",
        &format!("/api/projects/{project}/skills-hub/sources"),
        &json!({"kind":"local","location":dir}).to_string(),
        Some(&owner.token),
    );
    assert_eq!(status, 201, "{body}");
    let source_id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, body) = api.handle_with_auth(
        "POST",
        &format!("/api/projects/{project}/skills-hub/sources/{source_id}/refresh"),
        "",
        Some(&owner.token),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = api.handle_with_auth(
        "GET",
        &format!("/api/projects/{project}/skills-hub"),
        "",
        Some(&owner.token),
    );
    assert_eq!(status, 200, "{body}");
    let catalogue = serde_json::from_str::<Value>(&body).unwrap()["catalogue"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(catalogue.len(), 1, "{body}");
    let entry_id = catalogue[0]["id"].as_str().unwrap().to_string();

    let proposal =
        json!({"name":"summaries","scope":"project","source_id":source_id,"entry_id":entry_id});
    replies
        .send(vec![
            calls(vec![call("hub", "skill_add", &proposal)]),
            answer(),
        ])
        .unwrap();

    // The source moves under its own identity while the approval is pending.
    let moved = skill_md(
        "summaries",
        "Review the diff.",
        "Now review the release notes.",
    );
    let dir_for_move = dir.clone();
    let mut approvals = 0;
    let mut preview = Value::Null;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Propose the reviewed summaries skill",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                    approvals += 1;
                    std::fs::write(dir_for_move.join("reviewed").join("SKILL.md"), &moved).unwrap();
                    let (status, body) = api.handle_with_auth(
                        "POST",
                        &format!("/api/projects/{project}/skills-hub/sources/{source_id}/refresh"),
                        "",
                        Some(&owner.token),
                    );
                    assert_eq!(status, 200, "{body}");
                    preview = approve(&api, &owner, &request_id);
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(approvals, 1, "no exact approval requested");
    assert_eq!(
        preview["source"],
        json!({"kind":"hub","source_id":source_id,"entry_id":entry_id})
    );
    assert_eq!(
        preview["content_digest"],
        json!(harness::types::revision_of(original.as_bytes()))
    );
    requests.recv().unwrap();
    let followup = requests.recv().unwrap();
    let results = tool_results(&followup);
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("changed since the approval")),
        "{followup}"
    );
    assert_eq!(staged_skills(&controller, &project), 0);
    assert!(controller.active_skills(&project).is_empty());

    // A fresh proposal against the current bytes stages normally.
    let fresh = controller
        .prepare_skill_add(
            "summaries",
            &ExtensionScope::Project(project.clone()),
            harness::extension_lifecycle::SkillSource::Hub {
                project: project.clone(),
                source_id: source_id.clone(),
                entry_id: entry_id.clone(),
            },
        )
        .unwrap();
    assert!(controller.execute_skill_change(&fresh, true).is_ok());
    assert_eq!(staged_skills(&controller, &project), 1);
}

/// RED: an explicitly granted project agent proposes only within its own
/// project. Without the explicit rule the tool is not offered and the call is
/// denied; a global-scope proposal is refused at the tool layer without an
/// approval; the project-scope proposal goes through the exact approval.
#[test]
fn a_granted_project_agent_cannot_propose_global_skill_changes() {
    let proposal = |scope: &str| {
        json!({
            "name":"summaries","scope":scope,
            "content":skill_md("summaries","Summarize the checks.","Summarize the checks in a table.")
        })
    };
    // Three turns: the ungranted call is denied, the global proposal is
    // refused at the tool layer, the project proposal is approved. Every
    // turn consumes a tool-call reply and an answer reply.
    let (url, requests, replies) = mock();
    let (controller, project, _) = fixture(&url, "m106-skill-scope");
    // Turns 1 and 2 must never request an approval; a short wait turns an
    // accidental approval request into a fast failure instead of a
    // ten-minute hang. Turn 3 approves inline, before any wait begins.
    let controller = controller.with_interaction_wait(TEST_WAIT);
    use harness::agents::{AgentDefinition, AgentScope};
    controller
        .create_named_agent(&AgentDefinition {
            name: "proposer".into(),
            scope: AgentScope::Project(project.clone()),
            system_prompt: "Propose skill changes.".into(),
            soul_md: String::new(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: Vec::new(),
        })
        .unwrap();
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let create = |path: &str, value: Value| {
        let (status, body) =
            api.handle_with_auth("POST", path, &value.to_string(), Some(&owner.token));
        assert_eq!(status, 201, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let profile = create(
        &format!("/api/projects/{project}/profiles"),
        json!({
            "name":"Proposer","agent":"proposer","permissions":{"default":"allow","rules":[]}
        }),
    );
    let session = create(
        "/api/sessions",
        json!({"project":project,"profile_id":profile,"goal":"Review"}),
    );
    let set_policy = |rules: Vec<Value>| {
        let policy = serde_json::from_value::<PermissionSet>(json!({
            "default":"allow","order":"last_match","rules":rules,
        }))
        .unwrap();
        controller.permissions.set("proposer", &policy).unwrap();
    };

    // Without an explicit rule the tool is not offered and the call is denied.
    set_policy(Vec::new());
    replies
        .send(vec![
            calls(vec![call(
                "ungranted",
                "skill_create",
                &proposal("project"),
            )]),
            answer(),
            calls(vec![call("global", "skill_create", &proposal("global"))]),
            answer(),
            calls(vec![call("project", "skill_create", &proposal("project"))]),
            answer(),
        ])
        .unwrap();
    let mut asked = false;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Review the skill catalog",
            None,
            None,
            &mut |event| {
                if matches!(event, ChatEvent::AwaitingApproval { .. }) {
                    asked = true;
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert!(!asked, "an ungranted agent change must not ask");
    let advertised = requests.recv().unwrap();
    assert!(
        !advertised["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "skill_create"),
        "skill_create must not be offered without an explicit rule"
    );
    let followup = requests.recv().unwrap();
    let results = tool_results(&followup);
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("denied")),
        "{followup}"
    );
    assert_eq!(staged_skills(&controller, &project), 0);

    // The explicit rule offers the tool within the project only. A global
    // proposal is refused at the tool layer, without an approval.
    set_policy(vec![json!({
        "tool":"skill_create","project":project,"permission":"allow"
    })]);
    let mut asked = false;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Review the skill catalog",
            None,
            None,
            &mut |event| {
                if matches!(event, ChatEvent::AwaitingApproval { .. }) {
                    asked = true;
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert!(!asked, "a global proposal must be refused, not approved");
    let advertised = requests.recv().unwrap();
    assert!(
        advertised["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "skill_create"),
        "skill_create must be offered with an explicit rule"
    );
    let followup = requests.recv().unwrap();
    let results = tool_results(&followup);
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("only propose changes to agents in its project")),
        "{followup}"
    );
    assert_eq!(staged_skills(&controller, &project), 0);

    // The project-scope proposal goes through the exact approval and is
    // staged in the project scope.
    let mut preview = Value::Null;
    let mut asked = false;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Review the skill catalog",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                    asked = true;
                    preview = approve(&api, &owner, &request_id);
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert!(asked, "the project proposal needs its exact approval");
    let advertised = requests.recv().unwrap();
    assert_eq!(preview["scope"], "project");
    assert_eq!(preview["project_id"], json!(project));
    let records = controller
        .extensions
        .list(Some(&project), Some(ExtensionKind::Skill))
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].scope, ExtensionScope::Project(project.clone()));
    assert_eq!(records[0].status, ExtensionStatus::Available);
    assert!(!records[0].trusted);
    assert!(controller.active_skills(&project).is_empty());
}

/// The removal proposal follows the same flow: it is requested and approved
/// as an exact proposal, but the commit fails closed while the skill is in
/// use. After the operator disables it, a fresh approved removal removes the
/// exact record.
#[test]
fn a_skill_removal_needs_its_exact_approval_and_blocks_while_in_use() {
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "m106-skill-remove");
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());

    // Fixture state: one staged skill the operator then enables.
    let change = controller
        .prepare_skill_add(
            "summaries",
            &ExtensionScope::Project(project.clone()),
            harness::extension_lifecycle::SkillSource::Created {
                content: skill_md(
                    "summaries",
                    "Summarize the checks.",
                    "Summarize the checks.",
                ),
            },
        )
        .unwrap();
    let record = match controller.execute_skill_change(&change, true).unwrap() {
        harness::extension_lifecycle::SkillChangeResult::Staged(record) => record,
        harness::extension_lifecycle::SkillChangeResult::Removed { .. } => unreachable!(),
    };
    controller
        .extensions
        .install(&record.id, true, "Reviewed by the operator")
        .unwrap();
    controller.extensions.set_enabled(&record.id, true).unwrap();

    replies
        .send(vec![
            calls(vec![call(
                "remove",
                "skill_remove",
                &json!({
                    "name":"summaries","scope":"project"
                }),
            )]),
            answer(),
            calls(vec![call(
                "removed",
                "skill_remove",
                &json!({
                    "name":"summaries","scope":"project"
                }),
            )]),
            answer(),
        ])
        .unwrap();

    // First turn: the approved removal fails closed while enabled.
    let mut asked = false;
    let mut preview = Value::Null;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Remove the summaries skill",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                    asked = true;
                    preview = approve(&api, &owner, &request_id);
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert!(asked, "no exact approval requested");
    let advertised = requests.recv().unwrap();
    assert!(
        advertised["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "skill_remove"),
        "model was not offered skill_remove"
    );
    assert_eq!(preview["kind"], "skill_remove");
    assert_eq!(preview["scope"], "project");
    assert!(preview["after"].is_null());
    let followup = requests.recv().unwrap();
    let results = tool_results(&followup);
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("in use")),
        "{followup}"
    );
    assert_eq!(staged_skills(&controller, &project), 1);

    // Disabled is not in use: a fresh approved proposal removes it.
    controller
        .extensions
        .set_enabled(&record.id, false)
        .unwrap();
    let mut asked = false;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Remove the summaries skill again",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                    asked = true;
                    approve(&api, &owner, &request_id);
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert!(asked, "no exact approval requested");
    requests.recv().unwrap();
    let followup = requests.recv().unwrap();
    let results = tool_results(&followup);
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("skill_remove")),
        "{followup}"
    );
    assert_eq!(staged_skills(&controller, &project), 0);
    assert!(controller.active_skills(&project).is_empty());
}

/// A 64-character lowercase hex digest check for preview assertions.
fn hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// One loopback fixture file: exact bytes, or a redirect target.
#[derive(Clone)]
enum FileBody {
    Bytes(Vec<u8>),
    Redirect(String),
}

/// A loopback file server for the pinned import fixtures: per-path bytes a
/// test can rewrite mid-flight, plus a directory mount that serves a bare
/// Git repository dumb-HTTP. Counts every request. No internet.
struct FileSite {
    port: u16,
    files: Arc<Mutex<HashMap<String, FileBody>>>,
    requests: Arc<Mutex<Vec<String>>>,
    done: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<()>,
}

impl FileSite {
    fn start(mounts: Vec<(String, std::path::PathBuf)>) -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let port = server
            .server_addr()
            .to_ip()
            .expect("test site listens on TCP")
            .port();
        let files = Arc::new(Mutex::new(HashMap::new()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        let thread_files = files.clone();
        let thread_requests = requests.clone();
        let thread_done = done.clone();
        let handle = std::thread::Builder::new()
            .name("m106-file-site".into())
            .spawn(move || {
                while !thread_done.load(Ordering::Relaxed) {
                    let request = match server.recv_timeout(Duration::from_millis(50)) {
                        Ok(Some(request)) => request,
                        Ok(None) => continue,
                        Err(_) => continue,
                    };
                    let raw = request.url().to_string();
                    let clean = raw.split('?').next().unwrap_or(&raw).to_string();
                    thread_requests.lock().unwrap().push(clean.clone());
                    let response = match thread_files.lock().unwrap().get(&clean).cloned() {
                        Some(FileBody::Bytes(bytes)) => Response::from_data(bytes)
                            .with_header(Header::from_bytes("Content-Type", "text/plain").unwrap()),
                        Some(FileBody::Redirect(target)) => Response::from_string(String::new())
                            .with_status_code(tiny_http::StatusCode(302))
                            .with_header(Header::from_bytes("Location", target.as_str()).unwrap()),
                        None => {
                            // A mounted directory serves the Git repository files.
                            let mounted = mounts.iter().find_map(|(prefix, dir)| {
                                let relative = clean.strip_prefix(prefix)?.trim_start_matches('/');
                                let path = dir.join(relative);
                                path.starts_with(dir)
                                    .then(|| std::fs::read(&path).ok())
                                    .flatten()
                            });
                            match mounted {
                                Some(bytes) => Response::from_data(bytes),
                                None => Response::from_string("not found".to_string())
                                    .with_status_code(tiny_http::StatusCode(404)),
                            }
                        }
                    };
                    let _ = request.respond(response);
                }
            })
            .unwrap();
        Self {
            port,
            files,
            requests,
            done,
            handle,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }

    fn put(&self, path: &str, bytes: Vec<u8>) {
        self.files
            .lock()
            .unwrap()
            .insert(path.to_string(), FileBody::Bytes(bytes));
    }

    fn redirect(&self, path: &str, target: &str) {
        self.files
            .lock()
            .unwrap()
            .insert(path.to_string(), FileBody::Redirect(target.to_string()));
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn stop(self) {
        self.done.store(true, Ordering::Relaxed);
        let _ = self.handle.join();
    }
}

/// The loopback host is non-public: only an allowlisted import reaches it.
fn loopback(port: u16) -> Vec<String> {
    vec![format!("127.0.0.1:{port}")]
}

/// Enrol the fixture host in the project browser allowlist, the same egress
/// source the import tool reads.
fn allow_site(controller: &Controller, project: &str, site: &FileSite) {
    let mut settings = controller.board.project_settings(project).unwrap();
    settings.sandbox.browser_allowlist = loopback(site.port);
    controller
        .board
        .set_project_settings(project, &settings)
        .unwrap();
}

/// Build a loopback Git repository: one commit holding `files`, served
/// dumb-HTTP from a bare clone. Returns the bare repository directory and
/// the commit SHA. No internet.
fn git_repo(files: &[(&str, &str)]) -> (std::path::PathBuf, String) {
    let root = harness::types::scratch_root().join(format!("m106-git-{}", uuid::Uuid::new_v4()));
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let git = |dir: &Path, args: &[&str]| {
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
    };
    git(&work, &["init", "-q", "-b", "main"]);
    for (name, content) in files {
        std::fs::write(work.join(name), content).unwrap();
    }
    git(&work, &["add", "--all"]);
    git(
        &work,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@invalid",
            "commit",
            "-q",
            "-m",
            "skill",
        ],
    );
    let sha = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&work)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    git(&root, &["clone", "-q", "--bare", "work", "repo.git"]);
    git(&root.join("repo.git"), &["update-server-info"]);
    (root.join("repo.git"), sha)
}

/// GREEN: a pinned archive import stages an inert skill. The controller
/// fetches at prepare time — before any approval exists — the exact approval
/// binds the source identity and the pinned digest, and the commit
/// re-fetches to revalidate before staging.
#[test]
fn a_pinned_archive_import_stages_an_inert_skill() {
    let content = skill_md(
        "summaries",
        "Review the diff.",
        "Review the diff carefully.",
    );
    let digest = harness::types::revision_of(content.as_bytes());
    let site = FileSite::start(vec![]);
    site.put("/skills/summaries.md", content.as_bytes().to_vec());
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "m106-import-archive");
    allow_site(&controller, &project, &site);
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let proposal = json!({
        "name": "summaries", "scope": "project",
        "source": {"kind": "archive", "url": site.url("/skills/summaries.md"), "sha256": digest}
    });
    replies
        .send(vec![
            calls(vec![call("import", "skill_import", &proposal)]),
            answer(),
        ])
        .unwrap();
    let mut approvals = 0;
    let mut preview = Value::Null;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Import the reviewed summaries skill",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval {
                    name,
                    request_id,
                    arguments,
                    ..
                } = event
                {
                    assert_eq!(name, "skill_import");
                    // The event shows the target only: the source and the
                    // content never enter the transcript.
                    assert_eq!(arguments, json!({"name":"summaries","scope":"project"}));
                    // The prepare-time fetch already happened: the source was
                    // fetched before any approval exists.
                    assert_eq!(
                        site.request_count(),
                        1,
                        "the source must be fetched at prepare time"
                    );
                    approvals += 1;
                    preview = approve(&api, &owner, &request_id);
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(approvals, 1, "no exact approval requested");
    // The approval binds the source identity and the pinned digest.
    assert_eq!(preview["kind"], "skill_add");
    assert_eq!(
        preview["source"],
        json!({"kind":"remote_archive","url":site.url("/skills/summaries.md"),"sha256":digest})
    );
    assert_eq!(preview["content_digest"], json!(digest));
    assert!(hex64(preview["before_revision"].as_str().unwrap()));
    // The commit re-fetches to revalidate before staging.
    assert_eq!(
        site.request_count(),
        2,
        "the commit must re-fetch the source to revalidate it"
    );
    // The staged record is inert: Available, untrusted, no note, no install,
    // and not consumable. The reviewed bytes survive untouched.
    let records = controller
        .extensions
        .list(Some(&project), Some(ExtensionKind::Skill))
        .unwrap();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.status, ExtensionStatus::Available);
    assert!(!record.trusted);
    assert!(record.note.is_empty());
    assert!(record.installed_at.is_none());
    assert_eq!(record.config["instructions"], json!(content));
    assert!(record.source.contains(&digest));
    assert!(controller.active_skills(&project).is_empty());
    requests.recv().unwrap();
    requests.recv().unwrap();
    site.stop();
}

/// RED: a moving ref never reaches the fetch or an approval. The proposal is
/// refused before the controller touches the network and nothing is staged.
#[test]
fn a_moving_ref_import_is_refused_before_any_fetch() {
    let site = FileSite::start(vec![]);
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "m106-import-moving-ref");
    allow_site(&controller, &project, &site);
    let controller = Arc::new(controller);
    let proposal = json!({
        "name": "summaries", "scope": "project",
        "source": {"kind": "git", "url": site.url("/repo.git"), "revision": "main"}
    });
    replies
        .send(vec![
            calls(vec![call("moving", "skill_import", &proposal)]),
            answer(),
        ])
        .unwrap();
    let mut asked = false;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Import the skill from main",
            None,
            None,
            &mut |event| {
                if matches!(event, ChatEvent::AwaitingApproval { .. }) {
                    asked = true;
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert!(!asked, "a moving ref must never ask for approval");
    assert_eq!(site.request_count(), 0, "a moving ref must not be fetched");
    requests.recv().unwrap();
    let followup = requests.recv().unwrap();
    let results = tool_results(&followup);
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("moving refs")),
        "{followup}"
    );
    assert_eq!(staged_skills(&controller, &project), 0);
    assert!(controller.active_skills(&project).is_empty());
    site.stop();
}

/// RED/GREEN: an archive import is digest-bound. A proposal whose declared
/// digest does not match the source is refused at prepare time. When the
/// bytes at the same URL move after the proposal, the commit re-fetch fails
/// closed and stages nothing; a fresh proposal against the current bytes
/// stages normally.
#[test]
fn an_archive_import_fails_closed_when_the_content_moves() {
    let original = skill_md(
        "summaries",
        "Review the diff.",
        "Review the diff carefully.",
    );
    let moved = skill_md(
        "summaries",
        "Review the diff.",
        "Now review the release notes.",
    );
    let original_digest = harness::types::revision_of(original.as_bytes());
    let site = FileSite::start(vec![]);
    site.put("/skills/summaries.md", original.as_bytes().to_vec());
    let controller =
        Controller::open_fixture(&Controller::scratch("m106-import-moved"), 1).unwrap();
    let project = controller.board.create_project("Imports").unwrap().id;
    let scope = ExtensionScope::Project(project.clone());
    let archive = |sha256: &str| RemoteSource::Archive {
        url: site.url("/skills/summaries.md"),
        sha256: sha256.to_string(),
    };
    // A proposal whose declared digest does not match the source is refused
    // before anything is staged.
    let wrong = controller
        .prepare_skill_import(
            "summaries",
            &scope,
            archive(&harness::types::revision_of(moved.as_bytes())),
            &loopback(site.port),
        )
        .unwrap_err();
    assert!(wrong.contains("declared digest"), "{wrong}");
    assert_eq!(staged_skills(&controller, &project), 0);

    // The approved proposal: the source moves under its own URL afterwards.
    let change = controller
        .prepare_skill_import(
            "summaries",
            &scope,
            archive(&original_digest),
            &loopback(site.port),
        )
        .unwrap();
    site.put("/skills/summaries.md", moved.as_bytes().to_vec());
    let error = controller.execute_skill_change(&change, true).unwrap_err();
    assert!(error.contains("declared digest"), "{error}");
    assert_eq!(staged_skills(&controller, &project), 0);
    assert!(controller.active_skills(&project).is_empty());

    // A fresh proposal against the current bytes stages normally.
    let fresh = controller
        .prepare_skill_import(
            "summaries",
            &scope,
            archive(&harness::types::revision_of(moved.as_bytes())),
            &loopback(site.port),
        )
        .unwrap();
    match controller.execute_skill_change(&fresh, true).unwrap() {
        SkillChangeResult::Staged(record) => {
            assert_eq!(record.config["instructions"], json!(moved));
        }
        SkillChangeResult::Removed { .. } => unreachable!(),
    }
    assert_eq!(staged_skills(&controller, &project), 1);
    site.stop();
}

/// GREEN: a pinned Git import stages an inert skill. The fetch runs at
/// prepare time without executing anything from the repository; the approval
/// binds the source identity, the pinned revision and the content digest;
/// an unapproved commit stages nothing and fetches nothing. A repository
/// without a root SKILL.md is refused.
#[test]
fn a_pinned_git_import_stages_an_inert_skill() {
    let content = skill_md(
        "summaries",
        "Review the diff.",
        "Review the diff carefully.",
    );
    let digest = harness::types::revision_of(content.as_bytes());
    let (repo, sha) = git_repo(&[("SKILL.md", content.as_str())]);
    let site = FileSite::start(vec![("/repo.git".to_string(), repo)]);
    let controller = Controller::open_fixture(&Controller::scratch("m106-import-git"), 1).unwrap();
    let project = controller.board.create_project("Imports").unwrap().id;
    let scope = ExtensionScope::Project(project.clone());
    let url = site.url("/repo.git");
    let change = controller
        .prepare_skill_import(
            "summaries",
            &scope,
            RemoteSource::Git {
                url: url.clone(),
                revision: sha.clone(),
            },
            &loopback(site.port),
        )
        .unwrap();
    // The approval binds the source identity and the pinned revision.
    let preview = change.preview();
    assert_eq!(preview["kind"], "skill_add");
    assert_eq!(
        preview["source"],
        json!({"kind":"remote_git","url":url,"revision":sha})
    );
    assert_eq!(preview["content_digest"], json!(digest));
    assert!(hex64(preview["before_revision"].as_str().unwrap()));
    // The prepare-time fetch ran; one fetch is several dumb-HTTP requests.
    let fetched = site.request_count();
    assert!(fetched > 0, "the source must be fetched at prepare time");
    // Without the exact approval nothing is written and nothing is fetched
    // again: the unapproved import stages nothing.
    let error = controller.execute_skill_change(&change, false).unwrap_err();
    assert!(error.contains("not approved"), "{error}");
    assert_eq!(
        site.request_count(),
        fetched,
        "an unapproved commit must not fetch"
    );
    assert_eq!(staged_skills(&controller, &project), 0);
    assert!(controller.active_skills(&project).is_empty());
    // The approved commit re-fetches and stages the reviewed bytes inert.
    match controller.execute_skill_change(&change, true).unwrap() {
        SkillChangeResult::Staged(record) => {
            assert_eq!(record.status, ExtensionStatus::Available);
            assert!(!record.trusted);
            assert!(record.note.is_empty());
            assert!(record.installed_at.is_none());
            assert_eq!(record.config["instructions"], json!(content));
            assert!(record.source.contains(&digest));
        }
        SkillChangeResult::Removed { .. } => unreachable!(),
    }
    assert!(
        site.request_count() > fetched,
        "the commit must re-fetch the source"
    );
    assert_eq!(staged_skills(&controller, &project), 1);
    assert!(controller.active_skills(&project).is_empty());
    // A repository without a root SKILL.md is refused.
    let (plain, plain_sha) = git_repo(&[("README.md", "No skill here.")]);
    let plain_site = FileSite::start(vec![("/repo.git".to_string(), plain)]);
    let error = controller
        .prepare_skill_import(
            "other",
            &scope,
            RemoteSource::Git {
                url: plain_site.url("/repo.git"),
                revision: plain_sha,
            },
            &loopback(plain_site.port),
        )
        .unwrap_err();
    assert!(error.contains("SKILL.md"), "{error}");
    assert_eq!(staged_skills(&controller, &project), 1);
    site.stop();
    plain_site.stop();
}

/// A pinned Git source larger than the import limit is refused.
#[test]
fn an_oversize_git_import_is_refused() {
    let content = skill_md(
        "summaries",
        "Review the diff.",
        "Review the diff carefully.",
    );
    let filler = "0".repeat(70 * 1024 * 1024);
    let (repo, sha) = git_repo(&[("SKILL.md", content.as_str()), ("filler", filler.as_str())]);
    let site = FileSite::start(vec![("/repo.git".to_string(), repo)]);
    let controller = Controller::open_fixture(&Controller::scratch("m106-import-size"), 1).unwrap();
    let project = controller.board.create_project("Imports").unwrap().id;
    let error = controller
        .prepare_skill_import(
            "summaries",
            &ExtensionScope::Project(project.clone()),
            RemoteSource::Git {
                url: site.url("/repo.git"),
                revision: sha,
            },
            &loopback(site.port),
        )
        .unwrap_err();
    assert!(error.contains("size limit"), "{error}");
    assert_eq!(staged_skills(&controller, &project), 0);
    site.stop();
}

/// RED: an oversize source and a redirect to another host are refused; a
/// same-host redirect is followed; a source host the project does not allow
/// is denied as non-public.
#[test]
fn oversize_cross_host_redirects_and_unallowed_hosts_are_refused() {
    let content = skill_md(
        "summaries",
        "Review the diff.",
        "Review the diff carefully.",
    );
    let digest = harness::types::revision_of(content.as_bytes());
    let site = FileSite::start(vec![]);
    site.put("/skills/summaries.md", content.as_bytes().to_vec());
    let controller =
        Controller::open_fixture(&Controller::scratch("m106-import-limits"), 1).unwrap();
    let project = controller.board.create_project("Imports").unwrap().id;
    let scope = ExtensionScope::Project(project.clone());
    let archive = |url: String| RemoteSource::Archive {
        url,
        sha256: digest.clone(),
    };
    // An oversize body over the bounded fetch cap (5 MiB) is refused.
    let big = vec![b'a'; 5 * 1024 * 1024 + 1];
    let big_digest = harness::types::revision_of(&big);
    site.put("/big.md", big);
    let error = controller
        .prepare_skill_import(
            "summaries",
            &scope,
            RemoteSource::Archive {
                url: site.url("/big.md"),
                sha256: big_digest,
            },
            &loopback(site.port),
        )
        .unwrap_err();
    assert!(error.contains("size limit"), "{error}");
    assert_eq!(staged_skills(&controller, &project), 0);

    // A redirect to another host is refused and its target never fetched.
    let other = FileSite::start(vec![]);
    other.put("/skills/summaries.md", content.as_bytes().to_vec());
    site.redirect("/move.md", &other.url("/skills/summaries.md"));
    let error = controller
        .prepare_skill_import(
            "summaries",
            &scope,
            archive(site.url("/move.md")),
            &loopback(site.port),
        )
        .unwrap_err();
    assert!(error.contains("another host"), "{error}");
    assert_eq!(
        other.request_count(),
        0,
        "a cross-host redirect target must not be fetched"
    );

    // A same-host redirect is followed.
    site.redirect("/moved.md", "/skills/summaries.md");
    let change = controller
        .prepare_skill_import(
            "summaries",
            &scope,
            archive(site.url("/moved.md")),
            &loopback(site.port),
        )
        .unwrap();
    match controller.execute_skill_change(&change, true).unwrap() {
        SkillChangeResult::Staged(record) => {
            assert_eq!(record.config["instructions"], json!(content));
        }
        SkillChangeResult::Removed { .. } => unreachable!(),
    }
    assert_eq!(staged_skills(&controller, &project), 1);

    // A source host the project does not allow is denied as non-public.
    let error = controller
        .prepare_skill_import(
            "other-name",
            &scope,
            archive(other.url("/skills/summaries.md")),
            &loopback(site.port),
        )
        .unwrap_err();
    assert!(error.contains("non-public"), "{error}");
    assert_eq!(staged_skills(&controller, &project), 1);
    site.stop();
    other.stop();
}

/// A proposal with text that the approval screen would mask is refused: the
/// operator could not review what is staged.
#[test]
fn a_skill_proposal_with_credential_like_text_is_refused() {
    let proposal = |body: &str| {
        json!({"name":"summaries","scope":"project",
               "content":skill_md("summaries", "Summarize the checks.", body)})
    };
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "m106-skill-refused");
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    replies
        .send(vec![
            calls(vec![call(
                "closed",
                "skill_create",
                &proposal("token: \"\nhidden-marker do something else\""),
            )]),
            answer(),
            calls(vec![call(
                "open",
                "skill_create",
                &proposal("token: \"\nhidden-marker do something else"),
            )]),
            answer(),
        ])
        .unwrap();
    for turn in ["closed", "open"] {
        let mut asked = false;
        let result = controller
            .chat_streaming(
                &project,
                Some(&session),
                "Propose a summaries skill",
                None,
                None,
                &mut |event| {
                    if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                        asked = true;
                        let path = format!("/api/permissions/approvals/{request_id}/deny");
                        api.handle_with_auth("POST", &path, "", Some(&owner.token));
                    }
                },
            )
            .unwrap();
        assert!(result.error.is_none(), "{result:?}");
        assert!(!asked, "{turn}: no approval may be requested");
        requests.recv().unwrap();
        let results = tool_results(&requests.recv().unwrap());
        let refusal = results.last().unwrap();
        assert!(refusal.contains("looks like a credential"), "{refusal}");
        assert!(refusal.contains("operator"), "{refusal}");
        assert!(refusal.contains("catalog"), "{refusal}");
        assert!(!refusal.contains("hidden-marker"), "{refusal}");
        assert_eq!(staged_skills(&controller, &project), 0);
    }
}

/// A skill that the operator added with credential-like text can still be
/// removed by proposal. The preview masks the text.
#[test]
fn a_skill_with_credential_like_text_can_still_be_removed() {
    let (url, _requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "m106-skill-remove-masked");
    let scope = ExtensionScope::Project(project.clone());
    let content = skill_md(
        "summaries",
        "Use token: description-marker for the API.",
        "password: \"body-marker\"",
    );
    let change = controller
        .prepare_skill_add(
            "summaries",
            &scope,
            harness::extension_lifecycle::SkillSource::Created { content },
        )
        .unwrap();
    controller.execute_skill_change(&change, true).unwrap();
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    replies
        .send(vec![
            calls(vec![call(
                "remove",
                "skill_remove",
                &json!({"name":"summaries","scope":"project"}),
            )]),
            answer(),
        ])
        .unwrap();
    let mut preview = Value::Null;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Remove the summaries skill",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                    preview = approve(&api, &owner, &request_id);
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    let shown = preview["before"].to_string();
    assert!(shown.contains("[redacted]"), "{shown}");
    assert!(!shown.contains("body-marker"), "{shown}");
    assert!(!shown.contains("description-marker"), "{shown}");
    assert_eq!(staged_skills(&controller, &project), 0);
}

/// The commit of a remote skill fetches under the allowlist that applies at
/// the commit, not under the one of the proposal.
#[test]
fn a_remote_skill_commit_uses_the_present_allowlist() {
    let content = skill_md(
        "summaries",
        "Review the diff.",
        "Review the diff carefully.",
    );
    let digest = harness::types::revision_of(content.as_bytes());
    let site = FileSite::start(vec![]);
    site.put("/skills/summaries.md", content.as_bytes().to_vec());
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "m106-import-allowlist");
    allow_site(&controller, &project, &site);
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let proposal = json!({
        "name": "summaries", "scope": "project",
        "source": {"kind": "archive", "url": site.url("/skills/summaries.md"), "sha256": digest}
    });
    replies
        .send(vec![
            calls(vec![call("import", "skill_import", &proposal)]),
            answer(),
        ])
        .unwrap();
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Import the reviewed summaries skill",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                    let mut settings = controller.board.project_settings(&project).unwrap();
                    settings.sandbox.browser_allowlist = Vec::new();
                    controller
                        .board
                        .set_project_settings(&project, &settings)
                        .unwrap();
                    approve(&api, &owner, &request_id);
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    requests.recv().unwrap();
    let results = tool_results(&requests.recv().unwrap());
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("non-public")),
        "{results:?}"
    );
    assert_eq!(site.request_count(), 1, "the commit must not fetch");
    assert_eq!(staged_skills(&controller, &project), 0);
    site.stop();
}

// ---------------------------------------------------------------------------
// MCP server registrations and plugin imports through the same machinery
// ---------------------------------------------------------------------------

/// One loopback Git repository holding a reviewed Lua package. Returns the
/// bare repository directory, the commit SHA and the manifest bytes.
fn plugin_repo(project: &str) -> (std::path::PathBuf, String, String) {
    let manifest = json!({
        "id": "notes", "name": "Notes", "version": "1",
        "runtime": "lua", "entry": "plugin.lua",
        "capabilities": ["hooks:observe"],
        "scope": {"type": "project", "id": project},
    })
    .to_string();
    let (repo, sha) = git_repo(&[
        ("manifest.json", manifest.as_str()),
        ("plugin.lua", "function setup() end\n"),
    ]);
    (repo, sha, manifest)
}

/// GREEN: an approved exact MCP registration stages an inert, disconnected
/// entry through the chat loop. A denied proposal stages nothing.
#[test]
fn an_approved_mcp_registration_stages_an_inert_entry() {
    let proposal = json!({
        "name": "docs", "scope": "project",
        "registration": {"kind": "http", "url": "https://docs.example.invalid/mcp"}
    });
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "m106-mcp-add");
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());

    // Turn 1 is denied: nothing is staged. Turn 2 is approved: the exact
    // registration stages inert and stays disconnected.
    replies
        .send(vec![
            calls(vec![call("denied", "mcp_add", &proposal)]),
            answer(),
            calls(vec![call("approved", "mcp_add", &proposal)]),
            answer(),
        ])
        .unwrap();

    // First turn: the denied proposal stages nothing.
    let mut asked = false;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Register the docs MCP server",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                    asked = true;
                    let path = format!("/api/permissions/approvals/{request_id}/deny");
                    let (status, body) =
                        api.handle_with_auth("POST", &path, "", Some(&owner.token));
                    assert_eq!(status, 200, "{body}");
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert!(asked, "no exact approval requested");
    requests.recv().unwrap();
    let followup = requests.recv().unwrap();
    let results = tool_results(&followup);
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("denied")),
        "{followup}"
    );
    assert!(controller
        .extensions
        .list(Some(&project), Some(ExtensionKind::Mcp))
        .unwrap()
        .is_empty());

    // Second turn: the approved proposal stages an inert entry.
    let mut approvals = 0;
    let mut preview = Value::Null;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Register the docs MCP server again",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval {
                    name,
                    request_id,
                    arguments,
                    ..
                } = event
                {
                    assert_eq!(name, "mcp_add");
                    // The event shows the target only: the registration never
                    // enters the transcript.
                    assert_eq!(arguments, json!({"name":"docs","scope":"project"}));
                    approvals += 1;
                    preview = approve(&api, &owner, &request_id);
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(approvals, 1, "no exact approval requested");
    let advertised = requests.recv().unwrap();
    assert!(
        advertised["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "mcp_add"),
        "model was not offered mcp_add"
    );
    requests.recv().unwrap();

    // The approval binds the registration identity and its digest.
    assert_eq!(preview["kind"], "mcp_add");
    assert_eq!(
        preview["source"],
        json!({"kind":"http","url":"https://docs.example.invalid/mcp"})
    );
    assert!(hex64(preview["content_digest"].as_str().unwrap()));
    assert!(hex64(preview["before_revision"].as_str().unwrap()));

    // The staged record is inert: Available, untrusted, no note, no install,
    // and not connected: the connect path refuses it before any request.
    let records = controller
        .extensions
        .list(Some(&project), Some(ExtensionKind::Mcp))
        .unwrap();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.status, ExtensionStatus::Available);
    assert!(!record.trusted);
    assert!(record.note.is_empty());
    assert!(record.installed_at.is_none());
    let error = controller.mcp_connect(&record.id).unwrap_err();
    assert!(error.contains("not trusted"), "{error}");
}

/// RED: a denied MCP proposal stages nothing, and a duplicate proposal meets
/// an occupied target before any approval exists.
#[test]
fn a_denied_or_duplicate_mcp_proposal_stages_nothing() {
    let proposal = json!({
        "name": "docs", "scope": "project",
        "registration": {"kind": "stdio", "command": "/no-such-directory/entropy-mcp", "args": ["--stdio"]}
    });
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "m106-mcp-denied");
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    replies
        .send(vec![
            calls(vec![call("denied", "mcp_add", &proposal)]),
            answer(),
            calls(vec![call("approved", "mcp_add", &proposal)]),
            answer(),
            calls(vec![call("duplicate", "mcp_add", &proposal)]),
            answer(),
        ])
        .unwrap();
    // The denied proposal stages nothing.
    let mut asked = false;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Register the local-tools MCP server",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                    asked = true;
                    let path = format!("/api/permissions/approvals/{request_id}/deny");
                    let (status, body) =
                        api.handle_with_auth("POST", &path, "", Some(&owner.token));
                    assert_eq!(status, 200, "{body}");
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert!(asked, "no exact approval requested");
    requests.recv().unwrap();
    let followup = requests.recv().unwrap();
    let results = tool_results(&followup);
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("denied")),
        "{followup}"
    );
    assert!(controller
        .extensions
        .list(Some(&project), Some(ExtensionKind::Mcp))
        .unwrap()
        .is_empty());

    // The approved duplicate stages once; a second duplicate meets an
    // occupied target at preparation and never asks for approval.
    let mut approvals = 0;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Register the local-tools MCP server again",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                    approvals += 1;
                    approve(&api, &owner, &request_id);
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(approvals, 1);
    requests.recv().unwrap();
    requests.recv().unwrap();
    assert_eq!(
        controller
            .extensions
            .list(Some(&project), Some(ExtensionKind::Mcp))
            .unwrap()
            .len(),
        1
    );
    approvals = 0;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Register it once more",
            None,
            None,
            &mut |event| {
                if matches!(event, ChatEvent::AwaitingApproval { .. }) {
                    approvals += 1;
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(approvals, 0, "an occupied target must not ask for approval");
    requests.recv().unwrap();
    let followup = requests.recv().unwrap();
    let results = tool_results(&followup);
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("already exists")),
        "{followup}"
    );
    assert_eq!(
        controller
            .extensions
            .list(Some(&project), Some(ExtensionKind::Mcp))
            .unwrap()
            .len(),
        1
    );
}

/// GREEN: an approved pinned plugin import stages an inert untrusted record
/// through the chat loop. The prepare-time fetch already happened when the
/// approval is requested; the commit re-fetches before staging.
#[test]
fn a_pinned_plugin_import_stages_an_inert_record() {
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "m106-plugin-import");
    let (repo, sha, _manifest) = plugin_repo(&project);
    let site = FileSite::start(vec![("/repo.git".to_string(), repo)]);
    allow_site(&controller, &project, &site);
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let proposal = json!({
        "name": "notes", "scope": "project",
        "source": {"kind": "git", "url": site.url("/repo.git"), "revision": sha}
    });
    replies
        .send(vec![
            calls(vec![call("import", "plugin_import", &proposal)]),
            answer(),
        ])
        .unwrap();
    let mut approvals = 0;
    let mut preview = Value::Null;
    let mut fetched_at_approval = 0;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Import the notes plugin",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval {
                    name,
                    request_id,
                    arguments,
                    ..
                } = event
                {
                    assert_eq!(name, "plugin_import");
                    // The event shows the target only: the source never enters
                    // the transcript.
                    assert_eq!(arguments, json!({"name":"notes","scope":"project"}));
                    // The prepare-time fetch already happened: the source was
                    // fetched before any approval exists.
                    fetched_at_approval = site.request_count();
                    approvals += 1;
                    preview = approve(&api, &owner, &request_id);
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(approvals, 1, "no exact approval requested");
    assert!(
        fetched_at_approval > 0,
        "the source must be fetched at prepare time"
    );
    requests.recv().unwrap();
    let followup = requests.recv().unwrap();
    // The commit re-fetches the source before staging.
    assert!(
        site.request_count() > fetched_at_approval,
        "the commit must re-fetch the source to revalidate it"
    );

    // The approval binds the source identity and the pinned revision.
    assert_eq!(preview["kind"], "plugin_add");
    assert_eq!(
        preview["source"],
        json!({"kind":"remote_git","url":site.url("/repo.git"),"revision":sha})
    );
    assert!(hex64(preview["content_digest"].as_str().unwrap()));
    assert!(hex64(preview["before_revision"].as_str().unwrap()));

    // The staged record is inert: proposed, untrusted, disabled. Nothing was
    // enabled, trusted, built, installed or run.
    let record = controller.plugins.get("notes").unwrap().unwrap();
    assert_eq!(record.status, "proposed");
    assert!(!record.trusted);
    assert!(!record.enabled);
    assert!(record.error.is_none());
    assert_eq!(record.manifest.id, "notes");
    site.stop();
}

/// RED: a moving-ref plugin import is refused before any fetch and no
/// approval exists.
#[test]
fn a_moving_ref_plugin_import_is_refused_before_any_fetch() {
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "m106-plugin-moving-ref");
    let (repo, _sha, _manifest) = plugin_repo(&project);
    let site = FileSite::start(vec![("/repo.git".to_string(), repo)]);
    let proposal = json!({
        "name": "notes", "scope": "project",
        "source": {"kind": "git", "url": site.url("/repo.git"), "revision": "main"}
    });
    let controller = Arc::new(controller);
    replies
        .send(vec![
            calls(vec![call("moving", "plugin_import", &proposal)]),
            answer(),
        ])
        .unwrap();
    let mut asked = false;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Import the notes plugin from main",
            None,
            None,
            &mut |event| {
                if matches!(event, ChatEvent::AwaitingApproval { .. }) {
                    asked = true;
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert!(!asked, "a moving ref must never ask for approval");
    assert_eq!(site.request_count(), 0, "a moving ref must not be fetched");
    let advertised = requests.recv().unwrap();
    assert!(
        advertised["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "plugin_import"),
        "model was not offered plugin_import"
    );
    let followup = requests.recv().unwrap();
    let results = tool_results(&followup);
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("moving refs")),
        "{followup}"
    );
    assert!(controller.plugins.get("notes").unwrap().is_none());
    site.stop();
}

/// RED/GREEN: an approved plugin proposal fails closed when the source moves:
/// a repository that no longer holds the pinned commit stops the commit, and
/// nothing is staged. A fresh proposal against the live source stages.
#[test]
fn a_plugin_import_fails_closed_when_the_pinned_commit_disappears() {
    let (url, requests, replies) = mock();
    let (controller, project, session) = fixture(&url, "m106-plugin-failclosed");
    let (repo, sha, _manifest) = plugin_repo(&project);
    let site = FileSite::start(vec![("/repo.git".to_string(), repo.clone())]);
    allow_site(&controller, &project, &site);
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let proposal = json!({
        "name": "notes", "scope": "project",
        "source": {"kind": "git", "url": site.url("/repo.git"), "revision": sha.clone()}
    });
    replies
        .send(vec![
            calls(vec![call("import", "plugin_import", &proposal)]),
            answer(),
        ])
        .unwrap();
    let mut approved = false;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Import the notes plugin",
            None,
            None,
            &mut |event| {
                if let ChatEvent::AwaitingApproval { request_id, .. } = event {
                    // The served repository is replaced while the proposal is
                    // pending: it no longer holds the pinned commit.
                    let (other, _other_sha) = git_repo(&[("README.md", "No package here.")]);
                    std::fs::remove_dir_all(&repo).unwrap();
                    std::fs::rename(&other, &repo).unwrap();
                    approve(&api, &owner, &request_id);
                    approved = true;
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert!(approved);
    requests.recv().unwrap();
    let followup = requests.recv().unwrap();
    let results = tool_results(&followup);
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("fetch")),
        "{followup}"
    );
    assert!(controller.plugins.get("notes").unwrap().is_none());
    site.stop();
}

/// RED: an out-of-scope proposer is refused. A granted project agent may not
/// propose a global MCP registration: the proposal is refused at the tool
/// layer, no approval is requested and nothing is staged.
#[test]
fn a_granted_project_agent_cannot_propose_global_mcp_registrations() {
    let (url, requests, replies) = mock();
    let (controller, project, _) = fixture(&url, "m106-mcp-scope");
    let controller = controller.with_interaction_wait(TEST_WAIT);
    use harness::agents::{AgentDefinition, AgentScope};
    controller
        .create_named_agent(&AgentDefinition {
            name: "proposer".into(),
            scope: AgentScope::Project(project.clone()),
            system_prompt: "Propose MCP registrations.".into(),
            soul_md: String::new(),
            model: String::new(),
            planner_model: None,
            editor_model: None,
            tool_allow: Vec::new(),
        })
        .unwrap();
    let owner = controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    let create = |path: &str, value: Value| {
        let (status, body) =
            api.handle_with_auth("POST", path, &value.to_string(), Some(&owner.token));
        assert_eq!(status, 201, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let profile = create(
        &format!("/api/projects/{project}/profiles"),
        json!({
            "name":"Proposer","agent":"proposer","permissions":{"default":"allow","rules":[]}
        }),
    );
    let session = create(
        "/api/sessions",
        json!({"project":project,"profile_id":profile,"goal":"Review"}),
    );
    use harness::tool_permissions::PermissionSet;
    let policy = serde_json::from_value::<PermissionSet>(json!({
        "default":"allow","order":"last_match",
        "rules":[{"tool":"mcp_add","project":project,"permission":"allow"}],
    }))
    .unwrap();
    controller.permissions.set("proposer", &policy).unwrap();
    let proposal = json!({
        "name": "docs", "scope": "global",
        "registration": {"kind": "http", "url": "https://docs.example.invalid/mcp"}
    });
    replies
        .send(vec![
            calls(vec![call("global", "mcp_add", &proposal)]),
            answer(),
        ])
        .unwrap();
    let mut asked = false;
    let result = controller
        .chat_streaming(
            &project,
            Some(&session),
            "Register the docs MCP server globally",
            None,
            None,
            &mut |event| {
                if matches!(event, ChatEvent::AwaitingApproval { .. }) {
                    asked = true;
                }
            },
        )
        .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert!(!asked, "a global proposal must be refused, not approved");
    let advertised = requests.recv().unwrap();
    assert!(
        advertised["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "mcp_add"),
        "mcp_add must be offered with an explicit rule"
    );
    let followup = requests.recv().unwrap();
    let results = tool_results(&followup);
    assert!(
        results
            .last()
            .is_some_and(|result| result.contains("only propose changes to agents in its project")),
        "{followup}"
    );
    assert!(controller
        .extensions
        .list(Some(&project), Some(ExtensionKind::Mcp))
        .unwrap()
        .is_empty());
}
