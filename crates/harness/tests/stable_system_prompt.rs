//! The system prompt a provider receives must be byte-identical for every
//! request of one agent run: a change makes the provider re-read the whole
//! conversation (prompt-cache miss). Dynamic context therefore travels in
//! messages instead: guidance loaded mid-run is appended to the history as a
//! user message, and facts, skills and the turn-meter footer ride as one
//! trailing user message in a single request that is never saved. The system
//! prompt names the running agent and its model and never changes.

use harness::agent::{
    AgentError, AgentLoop, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage,
    ModelResponse, ProjectPolicy, RunOptions, ToolCall,
};
use harness::fixture::DisposableRepo;
use harness::instructions::Instructions;
use harness::tools::{ToolContext, ToolRegistry, ToolServices};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// What a provider receives as its system prompt: every System message joined,
/// exactly as chat_tools::system_text computes it.
fn system_text(messages: &[ModelMessage]) -> String {
    messages
        .iter()
        .filter_map(|message| match message {
            ModelMessage::System(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn context(repo: &DisposableRepo) -> ToolContext<'_> {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-stable".into(),
        owner: "tester".into(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    }
}

/// A context whose run has the messaging service wired: the coordination
/// guidance must appear for it, and only for it.
fn messaging_context(repo: &DisposableRepo) -> ToolContext<'_> {
    ToolContext {
        services: ToolServices {
            messaging: Some(Arc::new(
                harness::messaging::Messaging::open_in_memory().unwrap(),
            )),
            ..Default::default()
        },
        ..context(repo)
    }
}

/// A scripted worker: one read of a nested file (whose directory has its own
/// AGENTS.md, so the run loads new guidance mid-run), then an answer. Every
/// request is recorded.
struct Recorder {
    turn: AtomicUsize,
    requests: Arc<Mutex<Vec<Vec<ModelMessage>>>>,
}

impl ModelAdapter for Recorder {
    fn route(&self) -> InferenceRoute {
        InferenceRoute::Scripted
    }
    fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
        self.requests.lock().unwrap().push(messages.to_vec());
        let turn = self.turn.fetch_add(1, Ordering::Relaxed);
        if turn == 0 {
            Ok(ModelResponse::ToolCalls(vec![ToolCall {
                id: "read-1".into(),
                name: "read".into(),
                arguments: json!({"path": "dev/data.txt"}),
            }]))
        } else {
            Ok(ModelResponse::Text("done".into()))
        }
    }
}

/// Guidance loaded mid-run (a tool touches a directory with its own
/// AGENTS.md) must not rewrite the system message. It joins the history as a
/// user message, and the history only grows.
#[test]
fn guidance_loaded_mid_run_never_rewrites_the_system_prompt() {
    let repo = DisposableRepo::new("stable-prompt-guidance");
    repo.write("AGENTS.md", "root guidance marker");
    repo.write("dev/AGENTS.md", "nested guidance marker");
    repo.write("dev/data.txt", "payload");
    let state = DisposableRepo::new("stable-prompt-state");
    let root = repo.root.canonicalize().unwrap();
    let mut instructions = Instructions::new(Some(&root), None);
    instructions.load_initial(&state.root, &[]);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorder = Recorder {
        turn: AtomicUsize::new(0),
        requests: requests.clone(),
    };
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(recorder)]),
        ToolRegistry::builtins(),
    )
    .run_with_guidance(
        "read the nested data file",
        ProjectPolicy::scripted(),
        &context(&repo),
        RunOptions::default(),
        Some(&mut instructions),
    )
    .expect("the run finishes");
    assert_eq!(steps.len(), 1, "one tool step");
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "one request per turn");

    // (a) The system text is byte-identical across every request, only the
    // first message is ever a system prompt, and it names the running agent.
    let first = system_text(&requests[0]);
    assert!(
        first.contains("Agent: worker"),
        "the system prompt names the running agent: {first}"
    );
    assert!(
        first.contains("root guidance marker"),
        "run-start guidance stays in the system prompt"
    );
    for request in requests.iter() {
        assert_eq!(
            system_text(request),
            first,
            "the system prompt changed between requests"
        );
        assert!(
            request
                .iter()
                .skip(1)
                .all(|message| !matches!(message, ModelMessage::System(_))),
            "only the first message may be a system prompt"
        );
    }

    // (b) The history is append-only: the first request is a prefix of the
    // second.
    assert_eq!(
        requests[0],
        requests[1][..requests[0].len()],
        "the persisted history must only grow"
    );

    // (c) The mid-run guidance still reaches the model: exactly once, as a
    // user message in the later request, and never in the first.
    let nested = |message: &ModelMessage| matches!(message, ModelMessage::User(text) if text.contains("nested guidance marker"));
    assert!(
        !requests[0].iter().any(nested),
        "guidance not yet loaded must not appear early"
    );
    assert_eq!(
        requests[1].iter().filter(|message| nested(message)).count(),
        1,
        "the nested guidance reaches the model exactly once"
    );
}

/// The run-start system prompt makes `agent_message` the primary agent
/// coordination path whenever the run has the messaging service. The guidance
/// is part of the immutable prompt: it is built once and never rewritten.
#[test]
fn coordination_guidance_is_immutable_run_start_text() {
    let repo = DisposableRepo::new("stable-prompt-coordination");
    repo.write("AGENTS.md", "root guidance marker");
    repo.write("dev/data.txt", "payload");
    let state = DisposableRepo::new("stable-prompt-coordination-state");
    let root = repo.root.canonicalize().unwrap();
    let mut instructions = Instructions::new(Some(&root), None);
    instructions.load_initial(&state.root, &[]);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorder = Recorder {
        turn: AtomicUsize::new(0),
        requests: requests.clone(),
    };
    let ctx = messaging_context(&repo);
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(recorder)]),
        ToolRegistry::builtins(),
    )
    .run_with_guidance(
        "read the data file",
        ProjectPolicy::scripted(),
        &ctx,
        RunOptions::default(),
        Some(&mut instructions),
    )
    .expect("the run finishes");
    assert_eq!(steps.len(), 1, "one tool step");
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "one request per turn");
    let first = system_text(&requests[0]);
    assert!(
        first.contains("primary path for agent coordination"),
        "the run-start prompt names the coordination path: {first}"
    );
    assert!(
        first.contains("board_comment"),
        "the guidance keeps decisions on the board: {first}"
    );
    for request in requests.iter() {
        assert_eq!(
            system_text(request),
            first,
            "the system prompt changed between requests"
        );
    }
}

/// A run without the messaging service gets no coordination guidance: an
/// unavailable tool is never promised in the prompt.
#[test]
fn coordination_guidance_is_absent_without_the_messaging_service() {
    let repo = DisposableRepo::new("stable-prompt-no-coordination");
    repo.write("AGENTS.md", "root guidance marker");
    repo.write("dev/data.txt", "payload");
    let state = DisposableRepo::new("stable-prompt-no-coordination-state");
    let root = repo.root.canonicalize().unwrap();
    let mut instructions = Instructions::new(Some(&root), None);
    instructions.load_initial(&state.root, &[]);
    let recorder = Recorder {
        turn: AtomicUsize::new(0),
        requests: Arc::new(Mutex::new(Vec::new())),
    };
    let requests = recorder.requests.clone();
    let ctx = context(&repo);
    AgentLoop::new(
        InferenceRouter::new(vec![Box::new(recorder)]),
        ToolRegistry::builtins(),
    )
    .run_with_guidance(
        "read the data file",
        ProjectPolicy::scripted(),
        &ctx,
        RunOptions::default(),
        Some(&mut instructions),
    )
    .expect("the run finishes");
    let requests = requests.lock().unwrap();
    let first = system_text(&requests[0]);
    assert!(
        !first.contains("primary path for agent coordination"),
        "a run without messaging must not be told to coordinate: {first}"
    );
}

/// Guidance loaded mid-run must leave an audit row in the session
/// transcript, so card transcripts and the review UI show that nested
/// guidance was loaded. The row rides a role that chat replay skips — the
/// guidance already moves into the next run's system prompt — and it never
/// changes what the model saw.
#[test]
fn mid_run_guidance_leaves_a_replay_skipped_audit_row() {
    use harness::sessions::SessionRegistry;

    let repo = DisposableRepo::new("stable-prompt-guidance-audit");
    repo.write("AGENTS.md", "root guidance marker");
    repo.write("dev/AGENTS.md", "nested guidance marker");
    repo.write("dev/data.txt", "payload");
    let state = DisposableRepo::new("stable-prompt-state-audit");
    let root = repo.root.canonicalize().unwrap();
    let mut instructions = Instructions::new(Some(&root), None);
    instructions.load_initial(&state.root, &[]);
    let sessions = SessionRegistry::open_in_memory().unwrap();
    let session = sessions
        .create("worker", "fixture", "read the nested data file")
        .unwrap();
    let recorder = Recorder {
        turn: AtomicUsize::new(0),
        requests: Arc::new(Mutex::new(Vec::new())),
    };
    let steps = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(recorder)]),
        ToolRegistry::builtins(),
    )
    .run_with_guidance(
        "read the nested data file",
        ProjectPolicy::scripted(),
        &context(&repo),
        RunOptions {
            sessions: Some(&sessions),
            session_id: Some(&session.id),
            ..RunOptions::default()
        },
        Some(&mut instructions),
    )
    .expect("the run finishes");
    assert_eq!(steps.len(), 1, "one tool step");
    let transcript = sessions.transcript(&session.id).unwrap();
    let rows: Vec<_> = transcript
        .iter()
        .filter(|row| row.role == "system" && row.text.contains("Repository guidance loaded"))
        .collect();
    assert_eq!(
        rows.len(),
        1,
        "exactly one guidance audit row, got {transcript:?}"
    );
    assert!(
        rows[0].text.contains("dev/AGENTS.md"),
        "the audit row names the loaded guidance: {}",
        rows[0].text
    );
}

/// Facts are reloaded every turn but travel as one trailing user message in
/// that request only, together with the turn-meter footer: they never enter
/// the system prompt and never accumulate in the history.
#[test]
fn facts_ride_as_one_trailing_message_and_never_enter_history() {
    use harness::controller::Controller;
    use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    use harness::server::Api;
    use serde_json::Value;

    let repo = DisposableRepo::new("stable-prompt-facts");
    repo.write("data.txt", "payload");
    let dir = Controller::scratch("stable-prompt-facts");
    let controller = Arc::new(Controller::open_event_memory_fixture(&dir, 1).unwrap());
    let project = controller.board.create_project("demo").unwrap();
    harness::git_projects::locate(&controller.board, &project.id, repo.root.to_str().unwrap())
        .unwrap();
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let read = |id: &str| {
        json!({"choices":[{"message":{"role":"assistant","tool_calls":[
            {"id":id,"type":"function","function":{"name":"read","arguments":json!({"path":"data.txt"}).to_string()}}
        ]}}]}).to_string()
    };
    let replies = vec![
        read("call-1"),
        read("call-2"),
        r#"{"choices":[{"message":{"role":"assistant","content":"done"}}]}"#.to_string(),
    ];
    std::thread::spawn(move || {
        for reply in replies {
            let Some(mut request) = server
                .recv_timeout(std::time::Duration::from_secs(60))
                .unwrap()
            else {
                return;
            };
            let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
            sink.lock().unwrap().push(body);
            request
                .respond(tiny_http::Response::from_string(reply))
                .unwrap();
        }
    });

    let api = Api::new(controller.clone());
    let profile = format!("/api/projects/{}/profiles/general/event-memory", project.id);
    assert_eq!(
        api.handle(
            "PUT",
            &format!("{profile}/mode"),
            r#"{"memory_mode":"event_log"}"#
        )
        .0,
        200
    );
    // The turn meter is on: its footer must ride in the trailing note, never
    // inside an older message.
    assert_eq!(
        api.handle(
            "PUT",
            &format!("/api/projects/{}/profiles/general/harness", project.id),
            r#"{"context_mode":"compaction","turn_meter":true}"#
        )
        .0,
        200
    );
    let session = controller
        .sessions
        .create("orchestrator", &project.id, "read the data")
        .unwrap();
    // A recorded event gives the fact a citation (facts require one).
    controller
        .sessions
        .append(&session.id, "user", "citation anchor for the fact")
        .unwrap();
    let (status, body) = api.handle(
        "POST",
        &format!("{profile}/facts"),
        r#"{"text":"Always greet with factomega","citations":[1]}"#,
    );
    assert_eq!(status, 201, "{body}");
    let fact: Value = serde_json::from_str(&body).unwrap();
    let id = fact["id"].as_str().expect("fact id");
    let (status, body) = api.handle(
        "PUT",
        &format!("{profile}/facts/{id}"),
        r#"{"accept":true}"#,
    );
    assert_eq!(status, 200, "{body}");

    let reply = controller
        .chat(
            &project.id,
            Some(&session.id),
            "Read the data file",
            None,
            None,
        )
        .unwrap();
    assert_eq!(reply.text, "done", "{:?}", reply.error);

    let system = |request: &Value| {
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "system")
            .filter_map(|message| message["content"].as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 3, "one request per turn");

    // (a) The system text is byte-identical across every request, and (f)
    // it names the running agent and its model.
    let first = system(&requests[0]);
    for request in requests.iter() {
        assert_eq!(
            system(request),
            first,
            "the system prompt changed between requests"
        );
    }
    assert!(
        first.contains("Agent: orchestrator"),
        "the system prompt names the running agent: {first}"
    );
    assert!(
        first.contains("model-x"),
        "the system prompt names the running model: {first}"
    );

    // The trailing per-request note is the only message that may differ
    // between turns: the fact note (and, from the second turn on, the meter
    // footer) closes the request and is never saved.
    fn trailing(request: &Value) -> &Value {
        let messages = request["messages"].as_array().unwrap();
        let last = messages.last().unwrap();
        assert_eq!(last["role"], "user", "a trailing note closes the request");
        last
    }
    fn history(request: &Value) -> Vec<Value> {
        let messages = request["messages"].as_array().unwrap();
        messages[..messages.len() - 1].to_vec()
    }

    for (turn, request) in requests.iter().enumerate() {
        let note = trailing(request)["content"].as_str().expect("text note");
        // (d) The fact note appears exactly once, at the tail.
        assert_eq!(note.matches("factomega").count(), 1, "{note}");
        for message in history(request) {
            assert!(
                !message["content"].to_string().contains("factomega"),
                "the fact note must not duplicate into history: {message}"
            );
        }
        // The meter footer rides in the same trailing note, never in an
        // older message.
        if turn == 0 {
            assert!(
                !note.contains("[meter]"),
                "the first turn has no meter: {note}"
            );
        } else {
            assert!(note.contains(&format!("[meter] turn {turn} ")), "{note}");
        }
        for message in history(request) {
            assert!(
                !message["content"].to_string().contains("[meter]"),
                "the meter must not edit an older message: {message}"
            );
        }
    }

    // (e) Every message of one request appears byte-identical in the next,
    // except the per-request trailing note: older messages are immutable.
    for pair in requests.windows(2) {
        let (before, after) = (history(&pair[0]), history(&pair[1]));
        assert_eq!(
            after[..before.len()],
            before,
            "an older message changed between requests"
        );
    }
}
