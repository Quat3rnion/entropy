use harness::agents::{AgentDefinition, AgentScope};
use harness::controller::Controller;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

fn post(api: &Api, path: &str, input: Value, expected: u16) -> Value {
    request(api, "POST", path, input, expected)
}

fn request(api: &Api, method: &str, path: &str, input: Value, expected: u16) -> Value {
    let (status, body) = api.handle(method, path, &input.to_string());
    assert_eq!(status, expected, "{path}: {body}");
    serde_json::from_str(&body).unwrap()
}

#[test]
fn active_goal_owner_reserves_name_across_projects() {
    assert_standing_binding(Binding::Goal, "active goal");
}

#[test]
fn active_specialist_agent_reserves_name_across_projects() {
    assert_standing_binding(
        Binding::Profile { archived: false },
        "saved specialist profile",
    );
}

#[test]
fn archived_specialist_agent_reserves_name_across_projects() {
    assert_standing_binding(
        Binding::Profile { archived: true },
        "saved specialist profile",
    );
}

#[test]
fn nonterminal_delegated_child_owner_reserves_name_across_projects() {
    assert_standing_binding(Binding::Child, "nonterminal delegated child");
}

enum Binding {
    Goal,
    Profile { archived: bool },
    Child,
}

fn assert_standing_binding(binding: Binding, message: &str) {
    let root = Controller::scratch("agent-create-standing-work");
    let api = Api::new(Arc::new(Controller::open_fixture(&root, 1).unwrap()));
    let c = &api.controller;
    let project = c.board.create_project("Standing work").unwrap().id;
    let other_project = c.board.create_project("Other project").unwrap().id;
    let name = "reviewer";
    let mut def = AgentDefinition {
        name: name.into(),
        soul_md: String::new(),
        system_prompt: "Review changes.".into(),
        model: String::new(),
        planner_model: None,
        editor_model: None,
        tool_allow: vec![],
        scope: AgentScope::Project(project.clone()),
    };
    c.create_named_agent(&def).unwrap();
    let saved = match binding {
        Binding::Goal => post(
            &api,
            &format!("/api/projects/{project}/goals"),
            json!({
                "title": "Review", "objective": "Review changes.",
                "criteria": ["Build passes"], "owner": name,
                "kind": {"type": "interval", "seconds": 60}
            }),
            201,
        ),
        Binding::Profile { archived } => {
            let path = format!("/api/projects/{project}/profiles");
            let saved = post(&api, &path, json!({"name": "Review", "agent": name}), 201);
            if archived {
                let id = saved["id"].as_str().unwrap();
                post(&api, &format!("{path}/{id}/archive"), json!({}), 200);
            }
            saved
        }
        Binding::Child => {
            let parent = c.board.create_card(&project, "Parent", "", 0, &[]).unwrap();
            post(
                &api,
                &format!("/api/cards/{}/children", parent.id),
                json!({"children": [{
                    "title": "Review", "goal": "Review changes.",
                    "deliverable": "Summary", "owner": name
                }]}),
                201,
            )
        }
    };
    c.agents.remove(name, def.scope.clone()).unwrap();
    drop(api);

    let api = Api::new(Arc::new(Controller::open_fixture(&root, 1).unwrap()));
    let c = &api.controller;
    def.system_prompt = "Review documentation.".into();
    for scope in [AgentScope::Project(other_project), AgentScope::Global] {
        def.scope = scope;
        let err = c.create_named_agent(&def).unwrap_err();
        assert!(err.contains(message), "{err}");
    }
    assert!(c.agents.get(name).unwrap().is_none());

    match binding {
        Binding::Goal => {
            let id = saved["id"].as_str().unwrap();
            post(&api, &format!("/api/goals/{id}/abandon"), json!({}), 200);
        }
        Binding::Profile { archived: false } => {
            let id = saved["id"].as_str().unwrap();
            request(
                &api,
                "PUT",
                &format!("/api/projects/{project}/profiles/{id}"),
                json!({"name": "Review", "agent": null}),
                200,
            );
        }
        Binding::Profile { archived: true } => return,
        Binding::Child => {
            let id = saved[0]["card_id"].as_str().unwrap();
            c.board.ready(id).unwrap();
            c.board.cancel(id).unwrap();
        }
    }
    c.create_named_agent(&def).unwrap();
}
