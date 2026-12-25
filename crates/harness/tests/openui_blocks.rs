//! A wrong openui-lang block goes back to the agent: `render` refuses it, and a
//! chat reply gets at most two correction requests.

use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use harness::sessions::InjectionKind;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server};

const GOOD: &str = "Here.\n```openui-lang\nroot = Stack([Text(\"ok\")])\n```";
const BAD: &str = "Here.\n```openui-lang\nroot = Stack([a])\n```";
const ASK: &str = "Interface block check: ";

type Hook = Box<dyn FnMut(usize) + Send>;

/// Answer successive requests with `replies`, recording each request body.
/// `before` runs before the answer to the request with that index.
fn serve(replies: Vec<Value>, mut before: Hook) -> (String, Arc<Mutex<Vec<Value>>>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    std::thread::spawn(move || {
        for (index, reply) in replies.into_iter().enumerate() {
            let Ok(mut request) = server.recv() else {
                return;
            };
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            sink.lock()
                .unwrap()
                .push(serde_json::from_str(&body).unwrap_or(Value::Null));
            before(index);
            if let Some(status) = reply["status"].as_u64() {
                let _ = request.respond(
                    Response::from_string(r#"{"error":{"message":"refused by the test"}}"#)
                        .with_status_code(status as u16),
                );
                continue;
            }
            let body = format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"delta":reply,"message":reply,"finish_reason":reply["finish"]}]})
            );
            let _ = request.respond(
                Response::from_string(body)
                    .with_header(Header::from_bytes("Content-Type", "text/event-stream").unwrap()),
            );
        }
    });
    (base, seen)
}

fn text(reply: &str) -> Value {
    json!({"content": reply})
}

fn setup(base: &str) -> (Arc<Controller>, String, String) {
    let controller = Arc::new(Controller::open_fixture(&Controller::scratch("openui"), 1).unwrap());
    let project = controller.board.create_project("blocks").unwrap().id;
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model-x",
            Some(base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    let session = controller
        .sessions
        .create("operator", &project, "blocks")
        .unwrap()
        .id;
    (controller, project, session)
}

fn chat(controller: &Arc<Controller>, project: &str, session: &str) -> String {
    let body = json!({"project_id":project,"session_id":session,"input":"Show it"}).to_string();
    let mut frames = String::new();
    Api::new(controller.clone())
        .stream_chat(&body, &mut |frame| frames.push_str(frame))
        .unwrap();
    frames
}

fn rows(controller: &Controller, session: &str) -> Vec<(String, String)> {
    controller
        .sessions
        .transcript(session)
        .unwrap()
        .into_iter()
        .filter(|row| row.role != "harness_notice")
        .map(|row| (row.role, row.text))
        .collect()
}

fn asked(rows: &[(String, String)]) -> usize {
    rows.iter()
        .filter(|(role, text)| role == "system" && text.starts_with(ASK))
        .count()
}

#[test]
fn the_validator_agrees_with_the_shared_programs() {
    let cases: Value = serde_json::from_str(include_str!("fixtures/openui_programs.json")).unwrap();
    for case in cases["programs"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let result = harness::openui::check(case["program"].as_str().unwrap());
        if let Some(component) = case["unsupported"].as_str() {
            let invalid = result.expect_err(name);
            assert_eq!(
                invalid.line as u64,
                case["line"].as_u64().unwrap(),
                "{name}"
            );
            assert!(invalid.message.ends_with(component), "{name}: {invalid}");
        } else if let Some(error) = case["error"].as_str() {
            let invalid = result.expect_err(name);
            assert_eq!(invalid.message, error, "{name}");
            assert_eq!(
                invalid.line as u64,
                case["line"].as_u64().unwrap(),
                "{name}"
            );
        } else {
            assert_eq!(result, Ok(()), "{name}");
        }
    }
    for case in cases["replies"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let bad: Vec<Value> = harness::openui::blocks(case["reply"].as_str().unwrap())
            .iter()
            .enumerate()
            .filter_map(|(at, source)| {
                harness::openui::check(source)
                    .err()
                    .map(|invalid| json!({"block": at + 1, "line": invalid.line}))
            })
            .collect();
        assert_eq!(Value::from(bad), case["bad"], "{name}");
    }
}

#[test]
fn a_long_chain_of_references_is_refused() {
    let mut program = String::from("root = a0\n");
    for i in 0..4000 {
        program.push_str(&format!("a{i} = a{}\n", i + 1));
    }
    program.push_str("a4000 = 1\n");
    let invalid = harness::openui::check(&program).unwrap_err();
    assert!(invalid.message.ends_with("nests too deeply"), "{invalid}");
}

#[test]
fn a_wrong_block_is_returned_one_time_and_a_valid_reply_ends_the_turn() {
    let (base, seen) = serve(
        vec![text(BAD), text(GOOD), text("unused")],
        Box::new(|_| {}),
    );
    let (controller, project, session) = setup(&base);
    let frames = chat(&controller, &project, &session);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    let sent = seen[1]["messages"].as_array().unwrap();
    let last = sent.last().unwrap();
    assert_eq!(last["role"], "user");
    let note = last["content"].to_string();
    assert!(
        note.contains(ASK) && note.contains("block 1") && note.contains("line 1: unknown name a"),
        "{note}"
    );
    // The system prompt and the sent history stay as they were.
    let first = seen[0]["messages"].as_array().unwrap();
    assert_eq!(&sent[..first.len()], &first[..]);
    let rows = rows(&controller, &session);
    let roles: Vec<_> = rows.iter().map(|row| row.0.as_str()).collect();
    // The last row is the usual action count of the turn.
    assert_eq!(
        roles,
        ["user", "assistant", "system", "assistant", "system"]
    );
    assert!(rows[2].1.starts_with(ASK) && !rows[4].1.starts_with(ASK));
    assert!(frames.contains("event: correction\n"), "{frames}");
}

#[test]
fn two_wrong_corrections_end_the_requests_and_the_next_turn_keeps_the_history() {
    let (base, seen) = serve(
        vec![text(BAD), text(BAD), text(BAD), text("Fine.")],
        Box::new(|_| {}),
    );
    let (controller, project, session) = setup(&base);
    chat(&controller, &project, &session);
    assert_eq!(seen.lock().unwrap().len(), 3);
    assert_eq!(asked(&rows(&controller, &session)), 2);
    let status = controller.sessions.get(&session).unwrap().unwrap().status;
    assert_eq!(status, harness::sessions::SessionStatus::Completed);
    // A controller restart replays the record and sends no second request.
    chat(&controller, &project, &session);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 4);
    let history = seen[3]["messages"].as_array().unwrap();
    let repeated = history
        .iter()
        .filter(|m| m["role"] == "user" && m["content"].to_string().contains(ASK))
        .count();
    assert_eq!(repeated, 2);
    assert_eq!(asked(&rows(&controller, &session)), 2);
}

#[test]
fn a_waiting_operator_message_goes_first() {
    let slot: Arc<Mutex<Option<(Arc<Controller>, String)>>> = Arc::default();
    let filled = slot.clone();
    let (base, seen) = serve(
        vec![text(BAD), text("Done.")],
        Box::new(move |index| {
            if index == 0 {
                let guard = filled.lock().unwrap();
                let (controller, session) = guard.as_ref().unwrap();
                controller
                    .sessions
                    .inject(session, InjectionKind::Queue, "Stop that, list the hosts")
                    .unwrap();
            }
        }),
    );
    let (controller, project, session) = setup(&base);
    *slot.lock().unwrap() = Some((controller.clone(), session.clone()));
    chat(&controller, &project, &session);
    assert_eq!(seen.lock().unwrap().len(), 2);
    let rows = rows(&controller, &session);
    assert_eq!(asked(&rows), 0, "{rows:?}");
    assert!(rows.iter().any(|row| row.0 == "queued"));
}

#[test]
fn render_refuses_a_wrong_program_without_an_interaction() {
    let call = json!({"tool_calls":[{"index":0,"id":"call-1","type":"function","function":{"name":"render",
        "arguments": json!({"title":"Plan","ui":"root = Stack([Gauge(1)])","await":"now"}).to_string()}}]});
    let (base, seen) = serve(vec![call, text("Done.")], Box::new(|_| {}));
    let (controller, project, session) = setup(&base);
    let frames = chat(&controller, &project, &session);
    assert!(!frames.contains("event: interaction\n"), "{frames}");
    let seen = seen.lock().unwrap().clone();
    let result = seen[1]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .to_string();
    assert!(
        result.contains("line 1: unsupported component Gauge"),
        "{result}"
    );
    let (status, list) = Api::new(controller.clone()).handle(
        "GET",
        &format!("/api/interactions?project={project}"),
        "",
    );
    assert_eq!(status, 200, "{list}");
    assert!(!list.contains("root = Stack"), "{list}");
}

const FAILED: &str = "Interface block correction failed: ";

fn done(frames: &str) -> Value {
    let data = frames.split("event: done\ndata: ").nth(1).expect(frames);
    serde_json::from_str(data.split('\n').next().unwrap()).unwrap()
}

#[test]
fn a_failed_correction_request_ends_the_turn_with_the_first_reply() {
    for failure in [
        json!({"status": 400}),
        json!({"content": "```openui-", "finish": "length"}),
    ] {
        let (base, seen) = serve(vec![text(BAD), failure.clone()], Box::new(|_| {}));
        let (controller, project, session) = setup(&base);
        let frames = chat(&controller, &project, &session);
        assert_eq!(seen.lock().unwrap().len(), 2);
        let answer = done(&frames);
        assert_eq!(answer["text"], BAD, "{failure} {frames}");
        assert!(answer["error"].is_null(), "{failure} {answer}");
        let rows = rows(&controller, &session);
        assert!(
            rows.iter()
                .any(|r| r.0 == "system" && r.1.starts_with(FAILED)),
            "{rows:?}"
        );
        let status = controller.sessions.get(&session).unwrap().unwrap().status;
        assert_eq!(
            status,
            harness::sessions::SessionStatus::Completed,
            "{failure}"
        );
    }
}

type Slot = Arc<Mutex<Option<(Arc<Controller>, String)>>>;

/// A turn in which `act` runs while the request with index `at` is open.
fn during(
    at: usize,
    replies: Vec<Value>,
    act: fn(&Arc<Controller>, &str),
) -> (
    String,
    Vec<(String, String)>,
    usize,
    Arc<Controller>,
    String,
) {
    let slot: Slot = Arc::default();
    let filled = slot.clone();
    let (base, seen) = serve(
        replies,
        Box::new(move |index| {
            if index == at {
                let guard = filled.lock().unwrap();
                let (controller, session) = guard.as_ref().unwrap();
                act(controller, session);
            }
        }),
    );
    let (controller, project, session) = setup(&base);
    *slot.lock().unwrap() = Some((controller.clone(), session.clone()));
    let frames = chat(&controller, &project, &session);
    let rows = rows(&controller, &session);
    let requests = seen.lock().unwrap().len();
    (frames, rows, requests, controller, session)
}

fn stop(controller: &Arc<Controller>, session: &str) {
    controller
        .sessions
        .inject(session, InjectionKind::Stop, "")
        .unwrap();
}

#[test]
fn a_stop_refuses_a_correction_and_is_not_hidden() {
    let (_, rows, requests, ..) = during(0, vec![text(BAD), text("unused")], stop);
    assert_eq!((requests, asked(&rows)), (1, 0), "{rows:?}");
    // A Stop while the correction request is out stays a Stop.
    let (_, rows, requests, controller, session) =
        during(1, vec![text(BAD), json!({"status": 400})], stop);
    assert_eq!(requests, 2);
    assert!(!rows.iter().any(|r| r.1.starts_with(FAILED)), "{rows:?}");
    let status = controller.sessions.get(&session).unwrap().unwrap().status;
    assert_eq!(status, harness::sessions::SessionStatus::Stopped);
}

#[test]
fn a_reached_spending_limit_refuses_a_correction() {
    fn spend(controller: &Arc<Controller>, _: &str) {
        let project = controller.board.projects().unwrap()[0].id.clone();
        let provider = controller.providers.list().unwrap()[0].id.clone();
        controller
            .pricing
            .set_override(&harness::pricing::PriceOverride {
                provider_id: provider.clone(),
                model_id: "model-x".into(),
                rates: harness::pricing::Rates {
                    input: 1_000_000.0,
                    ..Default::default()
                },
                free: false,
            })
            .unwrap();
        controller
            .usage
            .record_with_details(
                &harness::usage::UsageRecord {
                    id: "earlier".into(),
                    session_id: "other".into(),
                    attempt_id: "other".into(),
                    agent: "worker".into(),
                    model: "model-x".into(),
                    sample: harness::usage::UsageSample {
                        input_tokens: 20,
                        ..Default::default()
                    },
                    recorded_at: chrono::Utc::now(),
                },
                &harness::usage::UsageDetails {
                    project_id: Some(project.clone()),
                    provider_id: Some(provider),
                    model_id: Some("model-x".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let api = Api::new(controller.clone());
        let path = format!("/api/projects/{project}/spending");
        let (status, body) = api.handle("PUT", &path, r#"{"daily_limit_usd":1}"#);
        assert_eq!(status, 200, "{body}");
    }
    let (_, rows, requests, controller, session) =
        during(0, vec![text(BAD), text("unused")], spend);
    assert_eq!((requests, asked(&rows)), (1, 0), "{rows:?}");
    let status = controller.sessions.get(&session).unwrap().unwrap().status;
    assert_eq!(status, harness::sessions::SessionStatus::Completed);
}

/// Peak resident memory of this process in KiB.
#[cfg(target_os = "linux")]
fn peak() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmHWM:")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn a_string_with_many_references_is_not_copied() {
    let program = format!(
        "root = Stack([{}])\ns = \"{}\"",
        "s,".repeat(2000),
        "x".repeat(190_000)
    );
    let before = peak();
    assert_eq!(harness::openui::check(&program), Ok(()));
    let grown = peak() - before;
    // Copies would take 2000 x 190 KB, about 370 MB.
    assert!(grown < 200_000, "{grown} KiB");
}
