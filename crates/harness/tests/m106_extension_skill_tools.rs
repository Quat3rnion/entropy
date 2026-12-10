//! Model-proposed skill lifecycle tools: the exact approval flow, proposer
//! scopes, and the fail-closed commit through the real recorded chat loop.

use harness::chat_model::ChatEvent;
use harness::controller::Controller;
use harness::extension_catalog::{ExtensionKind, ExtensionScope, ExtensionStatus};
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::tool_permissions::{PermissionSet, Remember};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tiny_http::{Header, Response, Server};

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

/// GREEN: an approved exact proposal stages an inert skill. The preview is
/// redacted like the agent path redacts prompts; the staged record keeps the
/// reviewed bytes. A duplicate proposal is refused before any approval
/// exists, and a denied proposal stages nothing.
#[test]
fn an_approved_skill_create_stages_an_inert_skill_and_denials_stage_nothing() {
    let content = skill_md(
        "summaries",
        "Summarize the checks.",
        "Review the diff and report findings.\nConnect with api_key: sk-live-abc123secretvalue.",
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

    // The approval binds the reviewed content digest and redacts the content
    // for display, exactly like the agent path redacts prompts.
    assert_eq!(preview["kind"], "skill_add");
    assert_eq!(preview["source"], json!({"kind":"created"}));
    assert_eq!(
        preview["content_digest"],
        json!(harness::types::revision_of(content.as_bytes()))
    );
    let instructions = preview["after"]["config"]["instructions"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        !instructions.contains("sk-live-abc123secretvalue"),
        "{instructions}"
    );
    assert!(instructions.contains("[redacted]"), "{instructions}");

    // The staged record is inert: Available, untrusted, no note, no install,
    // and not consumable. The reviewed bytes survive redaction untouched.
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
    let controller = controller.with_interaction_wait(Duration::from_secs(2));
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
