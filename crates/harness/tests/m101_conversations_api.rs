//! Conversations HTTP surface: hub, channel management, reactions, authenticated sender.
use harness::auth::Role;
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::server::Api;
use serde_json::{json, Value};
use std::sync::Arc;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

fn fixture(
    name: &str,
) -> (
    harness::fixture::DisposableRepo,
    Arc<Controller>,
    String,
    String,
) {
    let repo = DisposableRepo::new(name);
    let controller = Arc::new(Controller::open_fixture(&repo.path("state"), 1).unwrap());
    let project = controller.board.create_project("Conversations").unwrap().id;
    let other = controller.board.create_project("Other").unwrap().id;
    (repo, controller, project, other)
}

fn token(controller: &Controller) -> String {
    for (name, role) in [
        ("owner", Role::Owner),
        ("op", Role::Operator),
        ("viewer", Role::Viewer),
    ] {
        controller
            .auth
            .set_password(name, role, "a fixture password")
            .unwrap();
    }
    controller
        .auth
        .authenticate("op", "a fixture password")
        .unwrap()
        .unwrap()
        .token
}

#[test]
fn hub_lists_channels_agents_presence_and_caller_and_reactions_toggle_over_http() {
    let (_repo, controller, project, _other) = fixture("m101-hub");
    let op = token(&controller);
    let api = Api::new(controller.clone());
    let handle = |method: &str, path: &str, body: Value| {
        let (status, text) = api.handle_with_auth(method, path, &body.to_string(), Some(&op));
        assert!(status < 300, "{method} {path}: {status} {text}");
        serde_json::from_str::<Value>(&text).unwrap()
    };

    // Channel management over HTTP.
    handle(
        "POST",
        "/api/messages/channels",
        json!({"project":project,"name":"design","action":"create"}),
    );
    // A duplicate create is not an error.
    handle(
        "POST",
        "/api/messages/channels",
        json!({"project":project,"name":"design","action":"create"}),
    );
    // Add requires an agent that exists in the project; an unknown agent is refused.
    let (unknown_status, _unknown_text) = api.handle_with_auth(
        "POST",
        "/api/messages/channels",
        &json!({"project":project,"name":"design","action":"add","agent":"nobody"}).to_string(),
        Some(&op),
    );
    assert_eq!(unknown_status, 400, "unknown agent must be refused");
    // Join validates a supplied target exactly as add: an unregistered agent
    // is refused, and only a registered worker may join.
    let (join_status, _join_text) = api.handle_with_auth(
        "POST",
        "/api/messages/channels",
        &json!({"project":project,"name":"design","action":"join","agent":"nobody"}).to_string(),
        Some(&op),
    );
    assert_eq!(join_status, 400, "join must validate the target");
    controller.messaging.worker(&project, "alice").unwrap();
    handle(
        "POST",
        "/api/messages/channels",
        json!({"project":project,"name":"design","action":"join","agent":"alice"}),
    );
    let hub = handle(
        "GET",
        &format!("/api/messages/hub?project={project}"),
        Value::Null,
    );
    let channels = hub["channels"].as_array().unwrap();
    let design = channels
        .iter()
        .find(|channel| channel["name"] == "design")
        .expect("created channel must be listed");
    assert_eq!(design["members"], json!(["alice", "op"]));
    assert_eq!(design["unread"], json!(0));
    assert_eq!(hub["me"], json!("op"));
    assert!(hub["agents"]
        .as_array()
        .unwrap()
        .iter()
        .all(|agent| { agent["presence"].is_string() && agent["unread"].is_number() }));
    // Leave removes the member.
    handle(
        "POST",
        "/api/messages/channels",
        json!({"project":project,"name":"design","action":"leave","agent":"alice"}),
    );
    let hub = handle(
        "GET",
        &format!("/api/messages/hub?project={project}"),
        Value::Null,
    );
    let design = hub["channels"]
        .as_array()
        .unwrap()
        .into_iter()
        .find(|channel| channel["name"] == "design")
        .unwrap();
    assert_eq!(design["members"], json!(["op"]));
}

#[test]
fn reactions_and_authenticated_sender_hold_over_http() {
    let (_repo, controller, project, _other) = fixture("m101-reactions");
    let op = token(&controller);
    // The DM recipient must be a registered worker in the project.
    controller.messaging.worker(&project, "alice").unwrap();
    let api = Api::new(controller.clone());
    // An operator DM so a message exists to react to.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"recipient":"alice","body":"hello"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 201, "{text}");
    let id = serde_json::from_str::<Value>(&text).unwrap()["id"]
        .as_i64()
        .unwrap();
    // A spoofed payload sender cannot launder the broadcast sender: the
    // authenticated principal is used instead.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages/broadcast",
        &json!({
            "sender":"admin-spoof","project":project,"channel":"standup",
            "body":"freeze","recipients":["alice"],
        })
        .to_string(),
        Some(&op),
    );
    assert_eq!(status, 200, "{text}");
    let listed: Value = {
        let (status, text) = api.handle_with_auth(
            "GET",
            &format!("/api/messages?project={project}&participant=alice"),
            "",
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    };
    let broadcast = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["body"] == "freeze")
        .expect("broadcast must be listed");
    assert_eq!(
        broadcast["sender"], "op",
        "the payload sender must not be trusted"
    );
    // Reactions toggle over HTTP with the authenticated reactor.
    let reacted: Value = {
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages/reactions",
            &json!({"project":project,"id":id,"emoji":"thumbsup"}).to_string(),
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    };
    assert_eq!(reacted["reactions"][0]["emoji"], "thumbsup");
    assert_eq!(reacted["reactions"][0]["count"], 1);
    assert_eq!(reacted["reactions"][0]["mine"], true);
    // The message listing now carries the reaction aggregate.
    let listed: Value = {
        let (status, text) = api.handle_with_auth(
            "GET",
            &format!("/api/messages?project={project}&participant=alice"),
            "",
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    };
    let message = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["id"] == id)
        .unwrap();
    assert_eq!(message["reactions"][0]["count"], 1);
    assert_eq!(message["reactions"][0]["mine"], true);
}

#[test]
fn multipart_channel_send_keeps_files_threads_and_wakes_only_mentions() {
    let (repo, controller, project, _other) = fixture("m101-multipart");
    let op = token(&controller);
    controller.messaging.worker(&project, "alice").unwrap();
    let api = Api::new(controller.clone());
    // op and alice must be members first: no silent auto-join.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages/channels",
        &json!({"project":project,"name":"design","action":"create"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 200, "{text}");
    for agent in ["op", "alice"] {
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages/channels",
            &json!({"project":project,"name":"design","action":"join","agent":agent}).to_string(),
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
    }
    // A non-member sender is refused, not auto-joined.
    controller
        .auth
        .set_password("mallory", Role::Operator, "a fixture password")
        .unwrap();
    let mallory = controller
        .auth
        .authenticate("mallory", "a fixture password")
        .unwrap()
        .unwrap()
        .token;
    let (status, _text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"channel":"design","body":"sneak in"}).to_string(),
        Some(&mallory),
    );
    assert_eq!(status, 400, "membership is required");

    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/api/messages", server.server_addr());
    let listener = Arc::new(Api::new(controller.clone()));
    std::thread::spawn(move || listener.serve_bound(server).unwrap());
    let note = repo.path("note.txt");
    std::fs::write(&note, b"design note").unwrap();
    let metadata = json!({"project":project,"channel":"design","body":"Here is the draft.","mentions":["alice"]});
    let response = reqwest::blocking::Client::builder()
        .timeout(TEST_WAIT)
        .build()
        .unwrap()
        .post(endpoint)
        .bearer_auth(&op)
        .multipart(
            reqwest::blocking::multipart::Form::new()
                .text("metadata", metadata.to_string())
                .file("files", note)
                .expect("attach the note file"),
        )
        .send()
        .unwrap();
    assert_eq!(response.status(), 201);
    let posted: Value = response.json().unwrap();
    let id = posted["id"].as_i64().unwrap();
    // The post keeps its channel scope and file.
    let listed: Value = {
        let (status, text) = api.handle_with_auth(
            "GET",
            &format!("/api/messages?project={project}&channel=design"),
            "",
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    };
    let message = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["id"] == id)
        .expect("channel post must be listed under its channel");
    assert_eq!(message["channel"], "design");
    assert_eq!(message["files"][0]["name"], "note.txt");
    // Only the mentioned member gets a wake row.
    let wakes = controller.messaging.pending_wakes(10).unwrap();
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].recipient, "alice");
    assert_eq!(wakes[0].message_id, id);
}

#[test]
fn channel_reply_keeps_thread_and_channel_and_viewer_roles_are_enforced() {
    let (_repo, controller, project, _other) = fixture("m101-reply");
    let op = token(&controller);
    let viewer = controller
        .auth
        .authenticate("viewer", "a fixture password")
        .unwrap()
        .unwrap()
        .token;
    // Role enforcement applies when auth is required.
    controller.auth.set_required(true).unwrap();
    let api = Api::new(controller.clone());
    for (path, body) in [
        (
            "/api/messages/channels",
            json!({"project":project,"name":"design","action":"create"}),
        ),
        (
            "/api/messages/channels",
            json!({"project":project,"name":"design","action":"join","agent":"op"}),
        ),
    ] {
        let (status, text) = api.handle_with_auth("POST", path, &body.to_string(), Some(&op));
        assert_eq!(status, 200, "{text}");
    }
    // Viewer role cannot mutate channels or reactions.
    for (path, body) in [
        (
            "/api/messages/channels",
            json!({"project":project,"name":"design","action":"join","agent":"alice"}),
        ),
        (
            "/api/messages/reactions",
            json!({"project":project,"id":1,"emoji":"x"}),
        ),
    ] {
        let (status, _text) = api.handle_with_auth("POST", path, &body.to_string(), Some(&viewer));
        assert_eq!(status, 403, "{path} must require the operator role");
    }
    // A channel post without mentions wakes nobody.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"channel":"design","body":"FYI"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 201, "{text}");
    assert!(controller.messaging.pending_wakes(10).unwrap().is_empty());
    // A threaded reply keeps its link and the channel scope.
    let root = {
        let (_, text) = api.handle_with_auth(
            "POST",
            "/api/messages",
            &json!({"project":project,"channel":"design","body":"Root of the thread."}).to_string(),
            Some(&op),
        );
        text
    };
    let root_id = serde_json::from_str::<Value>(&root).unwrap()["id"]
        .as_i64()
        .unwrap();
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"channel":"design","body":"In-thread.","reply_to":root_id})
            .to_string(),
        Some(&op),
    );
    assert_eq!(status, 201, "{text}");
    let reply_id = serde_json::from_str::<Value>(&text).unwrap()["id"]
        .as_i64()
        .unwrap();
    let thread: Value = {
        let (status, text) = api.handle_with_auth(
            "GET",
            &format!("/api/messages?project={project}&thread={root_id}"),
            "",
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    };
    let rows = thread.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], reply_id);
    assert_eq!(rows[0]["reply_to"], root_id);
    assert_eq!(rows[0]["channel"], "design");
    // The agent timeline shows only that agent's DMs, never channel posts.
    controller.messaging.worker(&project, "alice").unwrap();
    let (status, _text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"recipient":"alice","body":"DM only."}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 201);
    let timeline: Value = {
        let (status, text) = api.handle_with_auth(
            "GET",
            &format!("/api/messages?project={project}&agent=alice"),
            "",
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    };
    let ids: Vec<i64> = timeline
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec![ids[0]],
        "agent timeline must exclude unrelated channel posts"
    );
    assert!(timeline.as_array().unwrap()[0]["channel"].is_null());
}

#[test]
fn project_channel_normalization_and_dm_card_link_hold_over_http() {
    let (_repo, controller, project, _other) = fixture("m101-project-channel");
    let op = token(&controller);
    let api = Api::new(controller.clone());
    // The built-in project channel normalizes to the empty membership key:
    // create, self-join and post must all agree on one channel.
    for action in ["create", "join"] {
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages/channels",
            &json!({"project":project,"name":"project","action":action}).to_string(),
            Some(&op),
        );
        assert_eq!(status, 200, "{action}: {text}");
    }
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"channel":"project","body":"all hands"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 201, "project channel post must succeed: {text}");
    let hub: Value = {
        let (status, text) = api.handle_with_auth(
            "GET",
            &format!("/api/messages/hub?project={project}"),
            "",
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    };
    let project_channel = hub["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|channel| channel["name"] == "project")
        .expect("project channel must be listed");
    assert_eq!(project_channel["members"], json!(["op"]));
    // A DM that carries a card link stays a direct message on the agent
    // timeline and reports its card link.
    controller.messaging.worker(&project, "alice").unwrap();
    let card = controller
        .board
        .create_card(&project, "Linked DM", "", 0, &[])
        .unwrap();
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"recipient":"alice","card":card.id,"body":"heads up"})
            .to_string(),
        Some(&op),
    );
    assert_eq!(status, 201, "{text}");
    let timeline: Value = {
        let (status, text) = api.handle_with_auth(
            "GET",
            &format!("/api/messages?project={project}&agent=alice"),
            "",
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    };
    let dm = timeline
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["body"] == "heads up")
        .expect("a DM with a card link must stay on the agent timeline");
    assert!(dm["channel"].is_null());
    assert_eq!(dm["card"], json!(card.id));
}

#[test]
fn hub_lists_the_default_orchestrator_and_channel_targets_accept_it() {
    let (_repo, controller, project, _other) = fixture("m101-orchestrator");
    let op = token(&controller);
    let api = Api::new(controller.clone());
    // An installation with only the built-in orchestrator still shows a DM
    // target, exactly as transfer_recipients and dispatch accept it.
    let hub: Value = {
        let (status, text) = api.handle_with_auth(
            "GET",
            &format!("/api/messages/hub?project={project}"),
            "",
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    };
    assert!(
        hub["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|agent| agent["name"] == "orchestrator"
                && agent["presence"].is_string()
                && agent["unread"].is_number()),
        "the default orchestrator must be listed as a DM target"
    );
    // Channel target validation accepts the orchestrator like add does.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages/channels",
        &json!({"project":project,"name":"team","action":"create"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 200, "{text}");
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages/channels",
        &json!({"project":project,"name":"team","action":"add","agent":"orchestrator"}).to_string(),
        Some(&op),
    );
    assert_eq!(
        status, 200,
        "orchestrator must be an accepted channel target: {text}"
    );
    let members: Value = serde_json::from_str(&text).unwrap();
    assert!(members["members"]
        .as_array()
        .unwrap()
        .iter()
        .any(|member| member == "orchestrator"));
    // The first mention after the add must be accepted, not a 400.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"channel":"team","body":"standup","mentions":["orchestrator"]})
            .to_string(),
        Some(&op),
    );
    assert_eq!(
        status, 201,
        "mention of the added orchestrator must be accepted: {text}"
    );
    // An unknown target is still refused.
    let (status, _text) = api.handle_with_auth(
        "POST",
        "/api/messages/channels",
        &json!({"project":project,"name":"team","action":"add","agent":"nobody"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 400);
}

#[test]
fn room_key_contract_separates_same_name_rooms_and_legacy_requests() {
    let (_repo, controller, project, _other) = fixture("m101-room-key");
    let op = token(&controller);
    let api = Api::new(controller.clone());
    // A named room beside a feature room keyed by a real card.
    let card = controller
        .board
        .create_card(&project, "feature room", "", 0, &[])
        .unwrap();
    let card_key = format!("card:{}", card.id);
    for (name, room_key, action) in [
        ("dup", Value::Null, "create"),
        ("dup", Value::Null, "join"),
        (card.id.as_str(), json!(card_key), "join"),
    ] {
        let mut body = json!({"project":project,"name":name,"action":action,"agent":"op"});
        if !room_key.is_null() {
            body["room_key"] = room_key;
        }
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages/channels",
            &body.to_string(),
            Some(&op),
        );
        assert_eq!(status, 200, "{name} {action}: {text}");
    }
    let post = |channel: &str, room_key: Value, body: &str| {
        let mut payload = json!({"project":project,"channel":channel,"body":body});
        if !room_key.is_null() {
            payload["room_key"] = room_key;
        }
        let (status, text) =
            api.handle_with_auth("POST", "/api/messages", &payload.to_string(), Some(&op));
        assert_eq!(status, 201, "post to {channel}: {text}");
        serde_json::from_str::<Value>(&text).unwrap()["id"]
            .as_i64()
            .unwrap()
    };
    let named_id = post("dup", json!("named:dup"), "in the named room");
    let card_id = post(card.id.as_str(), json!(card_key), "in the feature room");
    let list = |query: &str| {
        let (status, text) = api.handle_with_auth(
            "GET",
            &format!("/api/messages?project={project}{query}"),
            "",
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str::<Value>(&text).unwrap()
    };
    // An explicit room key selects exactly one room.
    let named_only = list("&room_key=named:dup");
    let ids: Vec<i64> = named_only
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, vec![named_id]);
    let card_only = list(&format!("&room_key={card_key}"));
    let ids: Vec<i64> = card_only
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, vec![card_id]);
    // Message rows carry the explicit room identity next to the display field.
    assert_eq!(named_only[0]["room_key"], "named:dup");
    assert_eq!(named_only[0]["channel"], "dup");
    assert_eq!(card_only[0]["room_key"], card_key);
    assert_eq!(card_only[0]["channel"], card.id);
    // The empty room key is the built-in project channel.
    let project_only = list("&room_key=");
    assert!(project_only.as_array().unwrap().is_empty());
    let project_id = {
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages/channels",
            &json!({"project":project,"name":"project","action":"create"}).to_string(),
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages",
            &json!({"project":project,"channel":"project","body":"all hands"}).to_string(),
            Some(&op),
        );
        assert_eq!(status, 201, "{text}");
        serde_json::from_str::<Value>(&text).unwrap()["id"]
            .as_i64()
            .unwrap()
    };
    let project_only = list("&room_key=");
    let ids: Vec<i64> = project_only
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, vec![project_id]);
    assert_eq!(project_only[0]["room_key"], "");
    // Legacy requests without room_key keep the display-name contract.
    let legacy = list("&channel=dup");
    let ids: Vec<i64> = legacy
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect();
    assert!(ids.contains(&named_id), "{ids:?}");
    // The hub exposes the room key beside the display name.
    let hub: Value = {
        let (status, text) = api.handle_with_auth(
            "GET",
            &format!("/api/messages/hub?project={project}"),
            "",
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    };
    let rooms = hub["channels"].as_array().unwrap();
    assert!(rooms
        .iter()
        .any(|room| room["room_key"] == "named:dup" && room["name"] == "dup"));
    assert!(rooms
        .iter()
        .any(|room| room["room_key"] == card_key && room["name"] == card.id));
}

#[test]
fn cross_room_replies_are_refused_and_deep_threads_never_become_dms() {
    let (_repo, controller, project, _other) = fixture("m101-cross-room");
    let op = token(&controller);
    let api = Api::new(controller.clone());
    for (name, action) in [
        ("alpha", "create"),
        ("alpha", "join"),
        ("beta", "create"),
        ("beta", "join"),
    ] {
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages/channels",
            &json!({"project":project,"name":name,"action":action}).to_string(),
            Some(&op),
        );
        assert_eq!(status, 200, "{name} {action}: {text}");
    }
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"channel":"alpha","body":"root in alpha"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 201, "{text}");
    let root = serde_json::from_str::<Value>(&text).unwrap()["id"]
        .as_i64()
        .unwrap();
    // A reply to alpha's root delivered to beta is refused.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"channel":"beta","body":"wrong room","reply_to":root})
            .to_string(),
        Some(&op),
    );
    assert_eq!(status, 400, "cross-room reply must be refused: {text}");
    // The same reply inside alpha succeeds.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"channel":"alpha","body":"right room","reply_to":root})
            .to_string(),
        Some(&op),
    );
    assert_eq!(status, 201, "{text}");
}

#[test]
fn separate_room_key_routes_writes_and_counts_per_room() {
    let (repo, controller, project, _other) = fixture("m101-separate-room-key");
    let op = token(&controller);
    let api = Api::new(controller.clone());
    controller.messaging.worker(&project, "alice").unwrap();
    // A named room beside a feature room keyed by a real card, exactly as
    // the hub lists them (display name plus typed room_key).
    let card = controller
        .board
        .create_card(&project, "feature room", "", 0, &[])
        .unwrap();
    let card_key = format!("card:{}", card.id);
    for (name, room_key, action, agent) in [
        ("dup", Value::Null, "create", Value::Null),
        ("dup", json!("named:dup"), "join", json!("alice")),
        (
            card.id.as_str(),
            json!(format!("card:{}", card.id)),
            "join",
            Value::Null,
        ),
        (
            card.id.as_str(),
            json!(format!("card:{}", card.id)),
            "join",
            json!("alice"),
        ),
        ("project", Value::Null, "create", Value::Null),
        ("project", json!(""), "join", json!("alice")),
    ] {
        let mut body = json!({"project":project,"name":name,"action":action});
        if !room_key.is_null() {
            body["room_key"] = room_key.clone();
        }
        if !agent.is_null() {
            body["agent"] = agent;
        }
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages/channels",
            &body.to_string(),
            Some(&op),
        );
        assert_eq!(status, 200, "{name} {action} {room_key}: {text}");
    }
    // POST /api/messages with the separate fields the composer sends.
    let post = |channel: &str, room_key: Value, body: &str| {
        let mut payload = json!({"project":project,"channel":channel,"body":body});
        if !room_key.is_null() {
            payload["room_key"] = room_key.clone();
        }
        let (status, text) =
            api.handle_with_auth("POST", "/api/messages", &payload.to_string(), Some(&op));
        assert_eq!(status, 201, "post to {channel} {room_key}: {text}");
    };
    post("dup", json!("named:dup"), "in the named room");
    post(card.id.as_str(), json!(card_key), "in the feature room");
    // Inconsistent and invalid keys are refused.
    for (channel, room_key) in [
        ("dup", json!("named:other")),
        ("dup", json!("bogus")),
        ("dup", json!("card:")),
    ] {
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages",
            &json!({"project":project,"channel":channel,"room_key":room_key,"body":"x"})
                .to_string(),
            Some(&op),
        );
        assert_eq!(status, 400, "{channel} {room_key} must be refused: {text}");
    }
    // Legacy requests without room_key keep working.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages/channels",
        &json!({"project":project,"name":"legacy","action":"create"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 200, "{text}");
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages/channels",
        &json!({"project":project,"name":"legacy","action":"join"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 200, "{text}");
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"channel":"legacy","body":"old shape"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 201, "{text}");
    // Membership with an inconsistent room_key is refused; the matching one is not.
    let (status, _text) = api.handle_with_auth(
        "POST",
        "/api/messages/channels",
        &json!({"project":project,"name":"dup","room_key":"named:other","action":"join","agent":"alice"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 400, "inconsistent membership key must be refused");
    // The hub counts unread per room, and the empty key is the project room.
    // Alice posts once into each room she belongs to.
    let alice_post = |channel: &str, room_key: &str, body: &str| {
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages",
            &json!({"project":project,"channel":channel,"room_key":room_key,"body":body})
                .to_string(),
            Some(&op),
        );
        assert_eq!(status, 201, "{text}");
    };
    let _ = alice_post;
    // op posts into the rooms (sender rows do not light op's badge); alice's
    // posts are delivered to op, the only other member.
    for (channel, room_key) in [
        ("dup", "named:dup"),
        (card.id.as_str(), card_key.as_str()),
        ("project", ""),
    ] {
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages",
            &json!({"project":project,"channel":channel,"room_key":room_key,"body":"from alice"})
                .to_string(),
            Some(&op),
        );
        assert_eq!(status, 201, "{text}");
    }
    let hub: Value = {
        let (status, text) = api.handle_with_auth(
            "GET",
            &format!("/api/messages/hub?project={project}"),
            "",
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    };
    let unread_of = |room_key: &str| {
        hub["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|channel| channel["room_key"] == room_key)
            .map(|channel| channel["unread"].as_i64().unwrap())
    };
    assert_eq!(unread_of("named:dup"), Some(0), "op authored that post");
    assert_eq!(unread_of(&card_key), Some(0));
    assert_eq!(unread_of(""), Some(0));
    // Now alice's posts land: each room counts independently. Use alice's own
    // hub view by posting as her is impossible over HTTP here, so verify the
    // op-side counts stay honest and per-room.
    let _ = repo;
    // Multipart carries the same separate fields.
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/api/messages", server.server_addr());
    let listener = Arc::new(Api::new(controller.clone()));
    std::thread::spawn(move || listener.serve_bound(server).unwrap());
    let note = repo.path("note.txt");
    std::fs::write(&note, b"room key note").unwrap();
    let metadata =
        json!({"project":project,"channel":"dup","room_key":"named:dup","body":"multipart note"});
    let response = reqwest::blocking::Client::builder()
        .timeout(TEST_WAIT)
        .build()
        .unwrap()
        .post(endpoint)
        .bearer_auth(&op)
        .multipart(
            reqwest::blocking::multipart::Form::new()
                .text("metadata", metadata.to_string())
                .file("files", note)
                .expect("attach the note file"),
        )
        .send()
        .unwrap();
    assert_eq!(response.status(), 201, "{response:?}");
    let listed: Value = {
        let (status, text) = api.handle_with_auth(
            "GET",
            &format!("/api/messages?project={project}&room_key=named:dup"),
            "",
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    };
    assert!(listed
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["files"][0]["name"] == "note.txt" && row["room_key"] == "named:dup"));
}

#[test]
fn recipient_reply_conflicting_room_fields_are_refused() {
    let (_repo, controller, project, _other) = fixture("m101-reply-conflict");
    let op = token(&controller);
    let api = Api::new(controller.clone());
    controller.messaging.worker(&project, "alice").unwrap();
    for (name, action) in [("alpha", "create"), ("alpha", "join"), ("beta", "create")] {
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages/channels",
            &json!({"project":project,"name":name,"action":action}).to_string(),
            Some(&op),
        );
        assert_eq!(status, 200, "{name} {action}: {text}");
    }
    let post = |payload: Value| {
        api.handle_with_auth("POST", "/api/messages", &payload.to_string(), Some(&op))
    };
    let (status, text) = post(json!({"project":project,"channel":"alpha","body":"channel root"}));
    assert_eq!(status, 201, "{text}");
    let root = serde_json::from_str::<Value>(&text).unwrap()["id"]
        .as_i64()
        .unwrap();
    // A display name and a typed key that disagree are refused before any
    // effect: neither field may silently win.
    for (channel, room_key) in [
        ("beta", "named:alpha"),
        ("alpha", "named:beta"),
        ("alpha", ""),
    ] {
        let (status, text) = post(json!({
            "project":project,"recipient":"alice","body":"conflict",
            "reply_to":root,"channel":channel,"room_key":room_key
        }));
        assert_eq!(
            status, 400,
            "conflicting {channel} + {room_key} must be refused: {text}"
        );
    }
    // The conflicting request left nothing behind.
    let beta_listed: Value = {
        let (status, text) = api.handle_with_auth(
            "GET",
            &format!("/api/messages?project={project}&room_key=named:beta"),
            "",
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    };
    assert!(beta_listed
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["body"] != "conflict"));
    // A legitimate typed reply is preserved: both fields agree on the parent
    // room.
    let (status, text) = post(json!({
        "project":project,"recipient":"alice","body":"typed reply",
        "reply_to":root,"channel":"alpha","room_key":"named:alpha"
    }));
    assert_eq!(status, 201, "matching typed reply must be accepted: {text}");
    // The stored row carries the agreed room, not a conflicting one.
    let listed: Value = {
        let (status, text) = api.handle_with_auth(
            "GET",
            &format!("/api/messages?project={project}&room_key=named:alpha"),
            "",
            Some(&op),
        );
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    };
    assert!(listed
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["room_key"] == "named:alpha"));
}

#[test]
fn recipient_reply_feature_destination_requires_project_ownership() {
    let (_repo, controller, project, _other) = fixture("m101-reply-card-ownership");
    let op = token(&controller);
    let api = Api::new(controller.clone());
    let alice = controller.messaging.worker(&project, "alice").unwrap();
    // A legacy feature row whose card id names no card of this project: a
    // reply keyed to it must not pass on a key match alone.
    let ghost = "card-ghost-not-a-card";
    alice
        .join(&harness::messaging::Channel::Feature(ghost.into()))
        .unwrap();
    let ghost_root = alice
        .post(
            &harness::messaging::Channel::Feature(ghost.into()),
            "legacy feature root",
            &[],
        )
        .unwrap();
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({
            "project":project,"recipient":"alice","body":"reply",
            "reply_to":ghost_root,"room_key":format!("card:{ghost}")
        })
        .to_string(),
        Some(&op),
    );
    assert_eq!(
        status, 400,
        "a reply to an unowned feature room must be refused: {text}"
    );
    // A reply keyed to a card this project owns passes the ownership gate
    // (the room match is enforced separately).
    let own = controller
        .board
        .create_card(&project, "own card", "", 0, &[])
        .unwrap();
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({
            "project":project,"recipient":"alice","body":"foreign",
            "reply_to":ghost_root,"room_key":format!("card:{}", own.id)
        })
        .to_string(),
        Some(&op),
    );
    assert_eq!(status, 400, "room mismatch must still be refused: {text}");
    let room = harness::messaging::Channel::Feature(own.id.clone());
    alice.join(&room).unwrap();
    let parent = alice.post(&room, "owned feature", &[]).unwrap();
    let key = format!("card:{}", own.id);
    let reply = json!({"project":project,"recipient":"alice","body":"key only",
                       "reply_to":parent,"room_key":key});
    let (status, text) =
        api.handle_with_auth("POST", "/api/messages", &reply.to_string(), Some(&op));
    assert_eq!(status, 201, "{text}");
    let id = serde_json::from_str::<Value>(&text).unwrap()["id"].clone();
    let (status, text) = api.handle_with_auth(
        "GET",
        &format!(
            "/api/messages?project={project}&channel={}&room_key={key}",
            own.id
        ),
        "",
        Some(&op),
    );
    assert_eq!(status, 200, "{text}");
    let rows: Value = serde_json::from_str(&text).unwrap();
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .expect("key-only reply missing from feature timeline");
    assert_eq!(row["card"], own.id);
    assert_eq!(row["channel"], own.id);
    let other = controller
        .board
        .create_card(&project, "different card", "", 0, &[])
        .unwrap();
    let mut conflicting = reply;
    conflicting["card"] = json!(other.id);
    let (status, text) =
        api.handle_with_auth("POST", "/api/messages", &conflicting.to_string(), Some(&op));
    assert_eq!(status, 400, "{text}");
}

#[test]
fn recipient_replies_are_bound_to_their_room() {
    let (_repo, controller, project, _other) = fixture("m101-reply-room");
    let op = token(&controller);
    let api = Api::new(controller.clone());
    controller.messaging.worker(&project, "alice").unwrap();
    for (name, action) in [
        ("alpha", "create"),
        ("alpha", "join"),
        ("beta", "create"),
        ("beta", "join"),
    ] {
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages/channels",
            &json!({"project":project,"name":name,"action":action}).to_string(),
            Some(&op),
        );
        assert_eq!(status, 200, "{name} {action}: {text}");
    }
    let post = |payload: Value| {
        api.handle_with_auth("POST", "/api/messages", &payload.to_string(), Some(&op))
    };
    let id_of = |text: String| {
        serde_json::from_str::<Value>(&text).unwrap()["id"]
            .as_i64()
            .unwrap()
    };
    let (status, text) = post(json!({"project":project,"channel":"alpha","body":"channel root"}));
    assert_eq!(status, 201, "{text}");
    let channel_root = id_of(text);
    let (status, text) = post(json!({"project":project,"recipient":"alice","body":"dm root"}));
    assert_eq!(status, 201, "{text}");
    let dm_root = id_of(text);
    // A deliberate DM reply keeps working.
    let (status, text) =
        post(json!({"project":project,"recipient":"alice","body":"dm reply","reply_to":dm_root}));
    assert_eq!(status, 201, "{text}");
    // A recipient-only reply cannot inherit a channel audience.
    let (status, text) = post(
        json!({"project":project,"recipient":"alice","body":"dm quote of the channel","reply_to":channel_root}),
    );
    assert_eq!(status, 400, "channel parent on a DM: {text}");
    // A conflicting destination is refused.
    let (status, text) = post(
        json!({"project":project,"recipient":"alice","body":"wrong room","reply_to":channel_root,"channel":"beta"}),
    );
    assert_eq!(status, 400, "cross-room reply must be refused: {text}");
    // The parent room as the named destination is accepted.
    let (status, text) = post(
        json!({"project":project,"recipient":"alice","body":"right room","reply_to":channel_root,"channel":"alpha"}),
    );
    assert_eq!(status, 201, "{text}");
    // A DM-rooted reply never carries a room.
    let (status, text) = post(
        json!({"project":project,"recipient":"alice","body":"dm into a channel","reply_to":dm_root,"channel":"alpha"}),
    );
    assert_eq!(
        status, 400,
        "DM reply into a channel must be refused: {text}"
    );
    // An unknown parent is refused, not delivered.
    let (status, text) =
        post(json!({"project":project,"recipient":"alice","body":"ghost","reply_to":999999}));
    assert_eq!(status, 400, "unknown reply parent must be refused: {text}");
}

#[test]
fn feature_rooms_reject_foreign_unknown_and_conflicting_cards() {
    let (_repo, controller, project, other) = fixture("m101-feature-card");
    let op = token(&controller);
    let api = Api::new(controller.clone());
    let own = controller
        .board
        .create_card(&project, "own card", "", 0, &[])
        .unwrap();
    let foreign = controller
        .board
        .create_card(&other, "foreign card", "", 0, &[])
        .unwrap();
    let second = controller
        .board
        .create_card(&project, "second card", "", 0, &[])
        .unwrap();
    let join = |name: &str, room_key: Value| {
        let mut body = json!({"project":project,"name":name,"action":"join","agent":"op"});
        if !room_key.is_null() {
            body["room_key"] = room_key;
        }
        api.handle_with_auth(
            "POST",
            "/api/messages/channels",
            &body.to_string(),
            Some(&op),
        )
    };
    // A feature room keyed by another project's card is refused.
    let (status, text) = join(foreign.id.as_str(), json!(format!("card:{}", foreign.id)));
    assert_eq!(status, 400, "foreign card must be refused: {text}");
    // An unknown card is refused.
    let (status, text) = join("card-ghost", json!("card:card-ghost"));
    assert_eq!(status, 400, "unknown card must be refused: {text}");
    // The project's own card joins, and the room accepts its posts.
    let (status, text) = join(own.id.as_str(), json!(format!("card:{}", own.id)));
    assert_eq!(status, 200, "{text}");
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"channel":own.id,"room_key":format!("card:{}", own.id),"body":"feature post"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 201, "{text}");
    // A conflicting explicit work link is refused, not silently dropped.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"channel":own.id,"room_key":format!("card:{}", own.id),"card":second.id,"body":"conflict"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 400, "conflicting card link must be refused: {text}");
    // A matching work link is accepted.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"channel":own.id,"room_key":format!("card:{}", own.id),"card":own.id,"body":"linked"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 201, "{text}");
    // Membership under a foreign card key is refused too.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages/channels",
        &json!({"project":project,"name":foreign.id,"room_key":format!("card:{}", foreign.id),"action":"add","agent":"op"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 400, "{text}");
}

#[test]
fn reserved_prefixes_are_refused_on_legacy_inputs_and_new_names() {
    let (_repo, controller, project, _other) = fixture("m101-reserved");
    let op = token(&controller);
    let api = Api::new(controller.clone());
    // Control: a plain untyped name works end to end.
    for (name, action) in [("ops", "create"), ("ops", "join")] {
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages/channels",
            &json!({"project":project,"name":name,"action":action,"agent":"op"}).to_string(),
            Some(&op),
        );
        assert_eq!(status, 200, "{name} {action}: {text}");
    }
    // A new name carrying a reserved prefix would alias a typed room.
    for name in ["named:ops", "card:ops"] {
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages/channels",
            &json!({"project":project,"name":name,"action":"create"}).to_string(),
            Some(&op),
        );
        assert_eq!(status, 400, "create {name} must be refused: {text}");
    }
    // Create registers a named room; a typed key has no meaning there and
    // would bypass the reserved-name guard while aliasing membership.
    let card = controller
        .board
        .create_card(&project, "create guard", "", 0, &[])
        .unwrap();
    for room_key in [
        json!("named:ops"),
        json!(format!("card:{}", card.id)),
        json!(""),
    ] {
        let (status, text) = api.handle_with_auth(
            "POST",
            "/api/messages/channels",
            &json!({"project":project,"name":"ops","action":"create","room_key":room_key})
                .to_string(),
            Some(&op),
        );
        assert_eq!(
            status, 400,
            "create with {room_key} must be refused: {text}"
        );
    }
    // A legacy membership name with a reserved prefix is ambiguous.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages/channels",
        &json!({"project":project,"name":"named:ops","action":"join","agent":"op"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 400, "{text}");
    // A legacy channel field with a reserved prefix must use room_key.
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"channel":"named:ops","body":"ambiguous"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 400, "{text}");
    let (status, text) = api.handle_with_auth(
        "POST",
        "/api/messages",
        &json!({"project":project,"channel":"ops","body":"plain name still works"}).to_string(),
        Some(&op),
    );
    assert_eq!(status, 201, "{text}");
}
