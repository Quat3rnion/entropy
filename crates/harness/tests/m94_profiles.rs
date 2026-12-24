use harness::{controller::Controller, server::Api};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tiny_http::{Request, Response, Server};

fn call(api: &Api, method: &str, path: &str, data: Value) -> (u16, Value) {
    let (status, body) = api.handle(method, path, &data.to_string());
    (status, serde_json::from_str(&body).unwrap())
}

#[test]
fn existing_projects_get_general_and_can_add_specialists() {
    let controller = Arc::new(Controller::open_fixture(&Controller::scratch("m94"), 1).unwrap());
    let project = controller.board.create_project("Profiles").unwrap().id;
    let api = Api::new(controller);
    let path = format!("/api/projects/{project}/profiles");
    let (status, before) = call(&api, "GET", &path, json!(null));
    assert_eq!(status, 200, "{before}");
    assert_eq!(before["profiles"][0]["id"], "general");
    let (status, after) = call(&api, "POST", &path, json!({"name": "Research"}));
    assert_eq!(status, 201, "{after}");
    assert_eq!(after["name"], "Research");
    assert_ne!(after["id"], "general");
}

#[test]
fn legacy_session_and_schedule_rows_migrate_to_general() {
    let root = Controller::scratch("m94-legacy");
    {
        let legacy = Controller::open_fixture(&root, 1).unwrap();
        let project = legacy.board.create_project("Legacy").unwrap();
        let s = legacy
            .sessions
            .create("worker", &project.id, "Existing chat")
            .unwrap();
        legacy
            .sessions
            .append(&s.id, "assistant", "Existing reply")
            .unwrap();
        legacy
            .schedules
            .create_prompt(
                &project.id,
                "Existing prompt",
                harness::scheduler::ScheduleKind::Interval { seconds: 60 },
                chrono::Utc::now(),
            )
            .unwrap();
    }
    for file in ["sessions.db", "schedules.db"] {
        rusqlite::Connection::open(root.join(file))
            .unwrap()
            .execute_batch(&format!(
                "ALTER TABLE {} DROP COLUMN profile_id",
                file.trim_end_matches(".db")
            ))
            .unwrap();
    }
    let migrated = Controller::open_fixture(&root, 1).unwrap();
    let session = migrated.sessions.list(None).unwrap().pop().unwrap();
    assert_eq!(session.profile_id, "general");
    assert_eq!(
        migrated.sessions.transcript(&session.id).unwrap()[0].text,
        "Existing reply"
    );
    let schedule = migrated
        .schedules
        .list(Some(&session.project))
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(schedule.profile_id, "general");
    assert_eq!(
        schedule.target,
        harness::scheduler::ScheduleTarget::Prompt {
            text: "Existing prompt".into()
        }
    );
}

struct Fixture {
    controller: Arc<Controller>,
    project: String,
    provider: String,
    requests: mpsc::Receiver<(Value, Request)>,
}

impl Fixture {
    fn new() -> Self {
        let mock = Server::http("127.0.0.1:0").unwrap();
        let (send, requests) = mpsc::channel();
        let f = Self::with_endpoint(
            &format!("http://{}", mock.server_addr()),
            "mock-model",
            requests,
        );
        std::thread::spawn(move || {
            while let Ok(mut request) = mock.recv() {
                let body = serde_json::from_reader(request.as_reader()).unwrap();
                if send.send((body, request)).is_err() {
                    break;
                }
            }
        });
        f
    }

    fn with_endpoint(
        endpoint: &str,
        model: &str,
        requests: mpsc::Receiver<(Value, Request)>,
    ) -> Self {
        use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
        let controller =
            Arc::new(Controller::open_fixture(&Controller::scratch("m94"), 2).unwrap());
        let project = controller.board.create_project("Profiles").unwrap().id;
        let provider = controller
            .providers
            .create_with_protocol(
                "fixture",
                ProviderKind::Local,
                model,
                Some(endpoint),
                AuthSource::None,
                ProviderProtocol::OpenAI,
            )
            .unwrap()
            .id;
        Self {
            controller,
            project,
            provider,
            requests,
        }
    }

    fn api(&self, method: &str, path: &str, body: Value, expected: u16) -> Value {
        let (status, value) = call(&Api::new(self.controller.clone()), method, path, body);
        assert_eq!(status, expected, "{method} {path}: {value}");
        value
    }

    fn profile(&self, name: &str, mut config: Value) -> String {
        config["name"] = json!(name);
        self.api("POST", &self.path(), config, 201)["id"]
            .as_str()
            .unwrap()
            .into()
    }

    fn path(&self) -> String {
        format!("/api/projects/{}/profiles", self.project)
    }

    fn seed(&self, profile: &str, fact: &str) {
        let now = chrono::Utc::now();
        self.api(
            "POST",
            &format!("{}/{profile}/memory", self.path()),
            json!({
                "id":"","title":"The vault mascot","body":fact,"kind":"fact",
                "scope":{"type":"global"},"tags":[],"source":"operator","evidence":[],
                "salience":1.0,"confidence":1.0,"status":"active","pinned":true,"access_count":0,
                "created_at":now,"updated_at":now
            }),
            201,
        );
    }

    fn start(&self, path: &str, data: Value) -> std::thread::JoinHandle<(u16, Value)> {
        let api = Api::new(self.controller.clone());
        let path = path.to_owned();
        std::thread::spawn(move || call(&api, "POST", &path, data))
    }

    #[track_caller]
    fn next(&self) -> (Value, Request) {
        self.requests
            .recv_timeout(Duration::from_secs(60))
            .expect("model request")
    }

    fn chat(
        &self,
        input: &str,
        profile: &str,
        session: Option<&str>,
    ) -> std::thread::JoinHandle<(u16, Value)> {
        self.start("/api/chat", json!({"project_id":self.project, "profile_id":profile, "session_id":session, "input":input}))
    }
}

fn answer(request: Request, message: Value) {
    request
        .respond(Response::from_string(
            json!({
                "choices":[{"message":message}], "usage":{"prompt_tokens":12,"completion_tokens":7}
            })
            .to_string(),
        ))
        .unwrap();
}

fn say(request: Request, text: &str) {
    answer(request, json!({"content":text}));
}

fn tool(request: Request, step: &str, name: &str, arguments: Value) {
    answer(
        request,
        json!({"tool_calls":[{"id":step,"type":"function","function":{
            "name":name, "arguments":arguments.to_string()
        }}]}),
    );
}

fn system(body: &Value) -> &str {
    body["messages"][0]["content"].as_str().unwrap()
}

fn advertised(body: &Value, name: &str) -> bool {
    body["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|t| t["function"]["name"] == name))
}

fn last_message(body: &Value) -> &str {
    body["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap()
}

#[test]
fn switching_injects_fresh_memory_without_rewriting_the_transcript() {
    let f = Fixture::new();
    let a = f.profile(
        "Alpha",
        json!({"permissions":{"default":"allow","rules":[]}}),
    );
    let b = f.profile("Beta", json!({}));
    f.seed(&a, "mascot is LIME-LYNX");
    f.seed(&b, "mascot is COBALT-CROW");
    f.seed("general", "mascot is GENERAL-GECKO");
    let session = f.api(
        "POST",
        "/api/sessions",
        json!({
            "project":f.project,"profile_id":a,"goal":"Chat"
        }),
        201,
    );
    let id = session["id"].as_str().unwrap();
    let run = f.chat("What is the mascot?", &a, Some(id));
    let (request, reply) = f.next();
    assert!(system(&request).contains("LIME-LYNX"), "{request}");
    assert!(!system(&request).contains("COBALT-CROW"));
    assert!(!system(&request).contains("GENERAL-GECKO"));
    // A request for a fact in another database finds nothing even when
    // the model selects the correct legacy scope and exact text.
    tool(
        reply,
        "read-foreign",
        "memory",
        json!({"target":"project","operations":[
            {"action":"patch","old_text":"mascot is COBALT-CROW","content":"injected"}
        ]}),
    );
    let (request, reply) = f.next();
    assert!(
        last_message(&request).contains("matched 0 entries"),
        "{request}"
    );
    say(reply, "Prior answer stays.");
    assert_eq!(run.join().unwrap().0, 200);
    let path = format!("/api/sessions/{id}/profile");
    f.api("POST", "/api/chat", json!({"project_id":f.project,"session_id":id,"profile_id":b,"input":"Do not switch implicitly"}), 400);
    assert_eq!(
        f.api("PUT", &path, json!({"profile_id":b}), 200)["profile_id"],
        b
    );
    let run = f.chat("Check the mascot again", &b, Some(id));
    let (request, reply) = f.next();
    assert!(system(&request).contains("COBALT-CROW"), "{request}");
    assert!(!request.to_string().contains("LIME-LYNX"));
    assert!(request.to_string().contains("Prior answer stays."));
    say(reply, "Second turn.");
    assert_eq!(run.join().unwrap().0, 200);
    let rows = f.api(
        "GET",
        &format!("/api/sessions/{id}/transcript"),
        Value::Null,
        200,
    );
    assert!(rows.to_string().contains("Prior answer stays."));
    assert!(rows.to_string().contains("Second turn."));
    let run = f.chat("What is the mascot?", "general", None);
    let (request, reply) = f.next();
    assert!(system(&request).contains("GENERAL-GECKO"), "{request}");
    assert!(!system(&request).contains("COBALT-CROW"));
    say(reply, "General.");
    assert_eq!(run.join().unwrap().0, 200);
}

#[test]
fn tools_enforce_project_permissions_skill_grants_and_secret_references() {
    use harness::extension_catalog::{ExtensionKind, ExtensionScope};
    use harness::tool_permissions::{PermissionSet, ToolPermission, ToolRule};
    let f = Fixture::new();
    let default_agent = f.controller.agents.global().unwrap().name;
    let mut policy = PermissionSet::new(ToolPermission::Allow);
    policy
        .rules
        .push(ToolRule::legacy("read", ToolPermission::Deny));
    f.controller
        .permissions
        .set(&default_agent, &policy)
        .unwrap();
    let skill = |name: &str, marker: &str| {
        let row = f
            .controller
            .extensions
            .add_catalog(
                ExtensionKind::Skill,
                name,
                "operator",
                ExtensionScope::Project(f.project.clone()),
                json!({"instructions":marker, "files":{}}),
            )
            .unwrap();
        f.controller
            .extensions
            .install(&row.id, true, "test trust")
            .unwrap();
        f.controller.extensions.set_enabled(&row.id, true).unwrap();
        row.id
    };
    let own = skill("visible", "VISIBLE-SKILL");
    skill("hidden", "HIDDEN-SKILL");
    let seed_secret = f.chat("Request a fixture secret", "general", None);
    let (_, reply) = f.next();
    tool(
        reply,
        "request-secret",
        "secret_request",
        json!({
            "save_as":"not-granted","label":"Fixture","env":"FIXTURE","reason":"Test"
        }),
    );
    let secret = (0..1500)
        .find_map(|_| {
            let rows = f.api("GET", "/api/interactions", Value::Null, 200);
            rows.as_array()
                .and_then(|entries| {
                    entries
                        .iter()
                        .find_map(|row| row["id"].as_str().map(str::to_owned))
                })
                .or_else(|| {
                    std::thread::sleep(Duration::from_millis(40));
                    None
                })
        })
        .expect("secret request");
    f.api(
        "POST",
        &format!("/api/interactions/{secret}/secret"),
        json!({"value":"fixture-not-for-model"}),
        200,
    );
    let (_, reply) = f.next();
    say(reply, "Reference created.");
    assert_eq!(seed_secret.join().unwrap().0, 200);
    let p = f.profile(
        "Tooling",
        json!({"skill_ids":[own],"permissions":{"default":"allow","rules":[]}}),
    );
    let run = f.chat("Check grants $visible $hidden", &p, None);
    let (request, reply) = f.next();
    assert!(system(&request).contains("VISIBLE-SKILL"), "{request}");
    assert!(!system(&request).contains("HIDDEN-SKILL"));
    assert!(!advertised(&request, "read"));
    assert!(!advertised(&request, "runbook"));
    tool(reply, "force-read", "read", json!({"path":"sample.txt"}));
    let (status, result) = run.join().unwrap();
    assert_eq!(status, 200);
    assert!(
        result["error"]
            .as_str()
            .unwrap_or("")
            .contains("read is denied"),
        "{result}"
    );
    let run = f.chat("Try to reach a host", &p, None);
    let (_, reply) = f.next();
    tool(reply, "force-runbook", "runbook", json!({"action":"list"}));
    let (status, result) = run.join().unwrap();
    assert_eq!(status, 200);
    assert!(
        result["error"]
            .as_str()
            .unwrap_or("")
            .contains("runbook is denied"),
        "{result}"
    );
    let run = f.chat("Inspect the profile tool grants", &p, None);
    let (_, reply) = f.next();
    tool(reply, "list-skills", "skills_list", json!({}));
    let (request, reply) = f.next();
    assert!(last_message(&request).contains("visible"));
    assert!(!last_message(&request).contains("hidden"));
    tool(reply, "view-skill", "skill_view", json!({"name":"hidden"}));
    let (request, reply) = f.next();
    assert!(last_message(&request).contains("not granted"), "{request}");
    tool(
        reply,
        "secret",
        "managed_shell",
        json!({"command":"true","allowed":[],"secret_env":{"FIXTURE":"not-granted"}}),
    );
    let (request, reply) = f.next();
    assert!(
        last_message(&request).contains("secret reference is not granted"),
        "{request}"
    );
    assert!(!request.to_string().contains("fixture-not-for-model"));
    say(reply, "Boundaries checked.");
    assert_eq!(run.join().unwrap().0, 200);
    let run = f.chat(
        r#"@memory {"target":"user","operations":[{"action":"add","content":"side door"}]}"#,
        &p,
        None,
    );
    let (_, reply) = f.next();
    say(reply, "No direct tool actions.");
    let result = run.join().unwrap().1;
    assert_eq!(result["actions"], json!([]), "{result}");
    assert!(!f
        .api("GET", "/api/memory/graph", Value::Null, 200)
        .to_string()
        .contains("side door"));
}

#[test]
fn semantic_dispatch_uses_the_selected_agent_for_the_actual_card_session() {
    use harness::agents::{AgentDefinition, AgentScope};
    use harness::tool_permissions::{PermissionSet, ToolPermission};
    let f = Fixture::new();
    let repo = harness::fixture::DisposableRepo::new("specialist-choice");
    harness::git_projects::locate(&f.controller.board, &f.project, repo.root.to_str().unwrap())
        .unwrap();
    for (name, description) in [
        ("Accelerator", "GPU kernels"),
        ("Frontend", "Interaction design"),
    ] {
        f.controller
            .agents
            .upsert(&AgentDefinition {
                name: name.into(),
                system_prompt: format!("PRIVATE-{name}"),
                tool_allow: vec!["attributed_edit".into()],
                scope: AgentScope::Project(f.project.clone()),
                ..f.controller.agents.global().unwrap()
            })
            .unwrap();
        f.controller
            .permissions
            .set(name, &PermissionSet::new(ToolPermission::Allow))
            .unwrap();
        f.profile(
            name,
            json!({"agent":name,"auto_assign":true,"description":description,
            "permissions":{"default":"allow","rules":[]},
            "model":{"provider_id":f.provider,"model":"mock-model"}}),
        );
    }
    let card = f
        .controller
        .board
        .create_card(
            &f.project,
            "Improve keyboard navigation",
            "Fix tab order",
            1,
            &[],
        )
        .unwrap();
    let run = f.start(&format!("/api/cards/{}/auto-run", card.id), json!({}));
    let (routing, reply) = f.next();
    assert!(routing.to_string().contains("Interaction design"));
    assert!(!routing.to_string().contains("PRIVATE-"));
    assert!(!advertised(&routing, "read"));
    reply
        .respond(Response::from_string(
            json!({
                "choices":[{"message":{"content":r#"{"choice":2}"#},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":12,"completion_tokens":7}
            })
            .to_string(),
        ))
        .unwrap();
    let (worker, reply) = f.next();
    assert!(system(&worker).contains("PRIVATE-Frontend"));
    assert!(advertised(&worker, "attributed_edit"));
    assert!(!advertised(&worker, "managed_shell"));
    tool(
        reply,
        "fix-tab",
        "attributed_edit",
        json!({"path":"app.rs","after":"// changed tab order\n"}),
    );
    let (_, reply) = f.next();
    say(reply, "Done.");
    assert_eq!(run.join().unwrap().0, 200);
    let owner = f.controller.board.card(&card.id).unwrap().owner_profile;
    assert_ne!(owner, "general");
    assert!(f
        .controller
        .sessions
        .list(Some(&f.project))
        .unwrap()
        .iter()
        .any(|s| s.profile_id == owner && s.card_id.as_deref() == Some(&card.id)));
}

#[test]
fn card_owner_selects_the_specialist_and_schedules_use_the_same_scope() {
    let f = Fixture::new();
    let repo = harness::fixture::DisposableRepo::new("m94-card");
    harness::git_projects::locate(&f.controller.board, &f.project, repo.root.to_str().unwrap())
        .unwrap();
    let card = f
        .controller
        .board
        .create_card(&f.project, "Check mascot", "Report the mascot", 1, &[])
        .unwrap();
    let p = f.profile(
        "Build",
        json!({"model":{"provider_id":f.provider,"model":"mock-model"}}),
    );
    f.seed(&p, "mascot is INDIGO-IBIS");
    f.api(
        "PUT",
        &format!("/api/cards/{}/profile", card.id),
        json!({"profile_id":p}),
        200,
    );
    let run = f.start(&format!("/api/cards/{}/auto-run", card.id), json!({}));
    let (request, reply) = f.next();
    assert!(system(&request).contains("INDIGO-IBIS"), "{request}");
    assert!(!advertised(&request, "read"));
    say(reply, "Card answer.");
    assert_eq!(run.join().unwrap().0, 200);
    let sessions = f.controller.sessions.list(Some(&f.project)).unwrap();
    assert!(sessions
        .iter()
        .any(|s| s.profile_id == p && s.card_id.as_deref() == Some(&card.id)));
    let schedule = f.api(
        "POST",
        "/api/schedules",
        json!({
            "project_id":f.project, "profile_id":p,
            "target":{"type":"prompt","text":"Report the mascot"},
            "kind":{"type":"interval","seconds":3600}
        }),
        201,
    );
    assert_eq!(schedule["profile_id"], p);
    let path = format!("/api/schedules/{}/run", schedule["id"].as_str().unwrap());
    let run = f.start(&path, json!({}));
    let (request, reply) = f.next();
    assert!(system(&request).contains("INDIGO-IBIS"), "{request}");
    say(reply, "Schedule answer.");
    let (status, value) = run.join().unwrap();
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["detail"], "Schedule answer.");
    let scheduled_card = f
        .controller
        .board
        .create_card(&f.project, "Scheduled mascot", "Report the mascot", 1, &[])
        .unwrap();
    f.api(
        "PUT",
        &format!("/api/cards/{}/profile", scheduled_card.id),
        json!({"profile_id":p}),
        200,
    );
    let schedule = f.api(
        "POST",
        &format!("/api/cards/{}/schedule", scheduled_card.id),
        json!({"kind":{"type":"interval","seconds":3600}}),
        201,
    );
    assert_eq!(schedule["profile_id"], p);
    let path = format!("/api/schedules/{}/run", schedule["id"].as_str().unwrap());
    let run = f.start(&path, json!({}));
    let (request, reply) = f.next();
    assert!(system(&request).contains("INDIGO-IBIS"), "{request}");
    say(reply, "Scheduled card answer.");
    assert_eq!(run.join().unwrap().0, 200);
    assert!(f
        .controller
        .sessions
        .list(Some(&f.project))
        .unwrap()
        .iter()
        .any(|s| s.profile_id == p && s.card_id.as_deref() == Some(&scheduled_card.id)));
}

#[test]
fn the_owner_profile_selects_both_models_without_changing_memory_scope() {
    let f = Fixture::new();
    let repo = harness::fixture::DisposableRepo::new("m94-phases");
    harness::git_projects::locate(&f.controller.board, &f.project, repo.root.to_str().unwrap())
        .unwrap();
    let card = f
        .controller
        .board
        .create_card(&f.project, "Check mascot", "Use the mascot fact", 1, &[])
        .unwrap();
    let mut provider = f.controller.providers.get(&f.provider).unwrap().unwrap();
    provider.models = vec!["planner-model".into(), "editor-model".into()];
    f.controller.providers.upsert(&provider).unwrap();
    let p = f.profile(
        "Planner",
        json!({
            "planner_model":{"provider_id":f.provider,"model":"planner-model"},
            "editor_model":{"provider_id":f.provider,"model":"editor-model"},
            "permissions":{"default":"allow","rules":[]}
        }),
    );
    f.seed(&p, "mascot is SAFFRON-SWAN");
    f.api(
        "PUT",
        &format!("/api/cards/{}/profile", card.id),
        json!({"profile_id":p}),
        200,
    );
    let run = f.start(&format!("/api/cards/{}/auto-run", card.id), json!({}));
    let (request, reply) = f.next();
    assert_eq!(request["model"], "planner-model");
    assert!(!advertised(&request, "managed_shell"));
    assert!(system(&request).contains("SAFFRON-SWAN"));
    say(
        reply,
        r#"{"steps":["Review the fact"],"files":[],"checks":[]}"#,
    );
    let (request, reply) = f.next();
    assert_eq!(request["model"], "editor-model");
    assert!(advertised(&request, "managed_shell"));
    assert!(system(&request).contains("SAFFRON-SWAN"));
    say(reply, "Fact checked.");
    assert_eq!(run.join().unwrap().0, 200);
}

#[test]
fn viewers_cannot_edit_specialists_but_operators_can_clone_and_archive() {
    use harness::auth::Role;
    let f = Fixture::new();
    let auth = &f.controller.auth;
    for (name, role) in [
        ("owner", Role::Owner),
        ("viewer", Role::Viewer),
        ("operator", Role::Operator),
    ] {
        auth.set_password(name, role, "test fixture password")
            .unwrap();
    }
    auth.set_required(true).unwrap();
    let viewer = auth
        .authenticate("viewer", "test fixture password")
        .unwrap()
        .unwrap();
    let operator = auth
        .authenticate("operator", "test fixture password")
        .unwrap()
        .unwrap();
    let api = Api::new(f.controller.clone());
    let path = f.path();
    assert_eq!(
        api.handle_with_auth("GET", &path, "", Some(&viewer.token))
            .0,
        200
    );
    assert_eq!(
        api.handle_with_auth("POST", &path, r#"{"name":"Denied"}"#, Some(&viewer.token))
            .0,
        403
    );
    let (status, created) = api.handle_with_auth(
        "POST",
        &path,
        r#"{"name":"Allowed"}"#,
        Some(&operator.token),
    );
    assert_eq!(status, 201, "{created}");
    let created: Value = serde_json::from_str(&created).unwrap();
    let path = format!("{}/{}", path, created["id"].as_str().unwrap());
    assert_eq!(
        api.handle_with_auth(
            "POST",
            &format!("{path}/clone"),
            r#"{"name":"Clone"}"#,
            Some(&operator.token)
        )
        .0,
        201
    );
    assert_eq!(
        api.handle_with_auth(
            "POST",
            &format!("{path}/archive"),
            "{}",
            Some(&operator.token)
        )
        .0,
        200
    );
}

#[test]
#[ignore = "requires the free local Halogen provider"]
fn live_halogen_answers_from_each_private_memory() {
    let f = Fixture::with_endpoint(
        "http://192.168.50.177:8731/v1",
        "halogen-v2-abliterated",
        mpsc::channel().1,
    );
    let a = f.profile("Alpha", json!({}));
    let b = f.profile("Beta", json!({}));
    f.seed(&a, "The vault mascot is amber-wombat.");
    f.seed(&b, "The vault mascot is violet-gecko.");
    for (profile, own, other) in [
        (a, "amber-wombat", "violet-gecko"),
        (b, "violet-gecko", "amber-wombat"),
    ] {
        let reply = f.api("POST", "/api/chat", json!({"project_id":f.project, "profile_id":profile,
            "input":"Use only the remembered vault mascot. Return its exact hyphenated name, and no other text."
        }), 200);
        let text = reply["text"].as_str().unwrap_or("");
        assert!(text.contains(own) && !text.contains(other), "{reply}");
        println!("{text}");
    }
}
